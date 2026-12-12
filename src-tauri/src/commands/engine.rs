//! Engine commands: info, container list, the change feed the UI uses to
//! keep lists live, and choosing the engine (Settings).

use super::AppState;
use crate::containers::{self, ActionResult, ContainerAction, ContainerDetails};
use crate::engine::{self, ContainerItem, Endpoint, Engine, EngineInfo, EngineMessage};
use crate::engine_select::{self, Selection};
use crate::error::AppError;
use crate::settings::SettingsStore;
use bollard::query_parameters::ListContainersOptionsBuilder;
use futures_util::future::Either;
use futures_util::StreamExt;
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};

#[tauri::command]
pub async fn engine_info(state: State<'_, AppState>) -> Result<EngineInfo, AppError> {
    let e = state.engine();
    let info = e.docker()?.info().await.map_err(|x| e.error(x))?;
    Ok(engine::engine_info(e.endpoint.display(), info))
}

#[tauri::command]
pub async fn list_containers(state: State<'_, AppState>) -> Result<Vec<ContainerItem>, AppError> {
    let e = state.engine();
    let opts = ListContainersOptionsBuilder::new().all(true).build();
    let list = e
        .docker()?
        .list_containers(Some(opts))
        .await
        .map_err(|x| e.error(x))?;
    let mut items: Vec<ContainerItem> = list.into_iter().map(engine::container_item).collect();

    // Containers that aren't running have no ports in the list: show what
    // they're configured to publish. That never changes for a container id,
    // so each is inspected once (a few at a time) and remembered.
    let docker = e.docker()?;
    let missing: Vec<String> = {
        let cache = state.port_config.lock().unwrap();
        items
            .iter()
            .filter(|c| engine::needs_configured_ports(c) && !cache.contains_key(&c.id))
            .map(|c| c.id.clone())
            .collect()
    };
    let fetched: Vec<(String, Vec<String>)> = futures_util::stream::iter(missing)
        .map(|id| async move {
            // Gone meanwhile, or the engine refused: try again on the next list.
            let r = docker.inspect_container(&id, None).await.ok()?;
            Some((id, engine::configured_ports(&r)))
        })
        .buffer_unordered(8)
        .filter_map(|x| async move { x })
        .collect()
        .await;
    let mut cache = state.port_config.lock().unwrap();
    cache.extend(fetched);
    cache.retain(|id, _| items.iter().any(|c| &c.id == id));
    for c in items
        .iter_mut()
        .filter(|c| engine::needs_configured_ports(c))
    {
        c.configured_ports = cache.get(&c.id).cloned().unwrap_or_default();
    }
    Ok(items)
}

/// Starts (or restarts) this window's change feed. Runs until the app exits or
/// the UI calls this again (a reload): pings, reports connected, forwards
/// events, and on any failure reports disconnected and retries with backoff.
/// When the app switches engine it says so (`Switched`) and starts over on the
/// new one.
#[tauri::command]
pub fn watch_engine(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    on_message: Channel<EngineMessage>,
) -> Result<(), AppError> {
    let mut rx = state.engine_slot.subscribe();
    let task = tauri::async_runtime::spawn(async move {
        loop {
            let engine = rx.borrow_and_update().clone();
            // Some(true): switched; Some(false): the app is closing; None: the
            // window stopped listening.
            let switched = {
                let feed = std::pin::pin!(feed(&app, &engine, &on_message));
                let changed = std::pin::pin!(rx.changed());
                match futures_util::future::select(feed, changed).await {
                    Either::Left(_) => None,
                    Either::Right((r, _)) => Some(r.is_ok()),
                }
            };
            if switched != Some(true) {
                return;
            }
            let endpoint = rx.borrow().endpoint.display().to_string();
            if on_message.send(EngineMessage::Switched { endpoint }).is_err() {
                return;
            }
        }
    });
    // One feed per window: a reload replaces it, a pop-out gets its own.
    if let Some(old) = state
        .watchers
        .lock()
        .unwrap()
        .insert(window.label().to_string(), task)
    {
        old.abort();
    }
    Ok(())
}

/// One engine's feed; returns only when the window stops listening. While the
/// engine is unreachable and was found by looking, it looks again (which may
/// switch engine, ending this feed through `watch_engine`).
async fn feed(app: &AppHandle, engine: &Engine, on_message: &Channel<EngineMessage>) {
    let docker = match engine.docker() {
        Ok(d) => d.clone(),
        Err(e) => {
            let _ = on_message.send(EngineMessage::Disconnected { message: e.message });
            // A bad address stays bad until Settings change it.
            return std::future::pending().await;
        }
    };
    let endpoint = engine.endpoint.display().to_string();
    let mut delay = Duration::from_secs(1);
    loop {
        match docker.ping().await {
            Ok(_) => {
                delay = Duration::from_secs(1);
                if on_message.send(EngineMessage::Connected).is_err() {
                    return;
                }
                let mut events = docker.events(None);
                let reason = loop {
                    match events.next().await {
                        Some(Ok(ev)) => {
                            if let Some(msg) = engine::change_of(&ev) {
                                if on_message.send(msg).is_err() {
                                    return;
                                }
                            }
                        }
                        Some(Err(err)) => break engine::map_error(&endpoint, err).message,
                        None => break format!("The engine at {endpoint} closed the connection."),
                    }
                };
                if on_message
                    .send(EngineMessage::Disconnected { message: reason })
                    .is_err()
                {
                    return;
                }
            }
            Err(err) => {
                let message = engine::map_error(&endpoint, err).message;
                if on_message
                    .send(EngineMessage::Disconnected { message })
                    .is_err()
                {
                    return;
                }
                if engine.selection.keeps_looking() {
                    look_again(&app.state::<AppState>()).await;
                }
            }
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(10));
    }
}

/// How often Automatic looks again for an engine while disconnected.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// Automatic, disconnected: looks for an engine again (one window at a time,
/// at most every few seconds) and switches if it finds another.
async fn look_again(state: &AppState) {
    let Ok(mut last) = state.looking.try_lock() else {
        return; // another window is looking
    };
    if last.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
        return;
    }
    let setting = address_setting(&state.settings);
    let found = if setting.is_none() {
        Some(engine_select::resolve(&engine_select::Inputs::gather(None)).await)
    } else {
        None // an address was typed meanwhile: Settings switches
    };
    *last = Some(Instant::now());
    if let Some(found) = found {
        if state.engine().selection.keeps_looking() {
            state.replace_engine(found).await;
        }
    }
}

/// The address typed in Settings; None = Automatic.
pub fn address_setting(settings: &SettingsStore) -> Option<String> {
    settings
        .load()
        .values
        .get(engine_select::ADDRESS_KEY)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The engine in use and how it was chosen.
#[tauri::command]
pub fn engine_selection(state: State<'_, AppState>) -> Selection {
    state.engine().selection.clone()
}

fn checked_address(address: Option<String>) -> Result<Option<String>, AppError> {
    let address = address
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    if let Some(a) = &address {
        Endpoint::parse(a)?;
    }
    Ok(address)
}

/// Saves the engine choice (an address, or null for Automatic) and switches to
/// it straight away.
#[tauri::command]
pub async fn set_engine_address(
    state: State<'_, AppState>,
    address: Option<String>,
) -> Result<Selection, AppError> {
    let address = checked_address(address)?;
    state.settings.update(|s| match &address {
        Some(a) => {
            s.values
                .insert(engine_select::ADDRESS_KEY.into(), serde_json::json!(a));
        }
        None => {
            s.values.remove(engine_select::ADDRESS_KEY);
        }
    })?;
    // Not while a feed is looking: its answer would be for the old choice.
    let mut last = state.looking.lock().await;
    let selection = engine_select::resolve(&engine_select::Inputs::gather(address)).await;
    *last = Some(Instant::now());
    state.replace_engine(selection.clone()).await;
    Ok(selection)
}

/// What a choice would connect to, without saving it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineTest {
    pub selection: Selection,
    /// The engine's version when it answered.
    pub version: Option<String>,
    /// Why it didn't.
    pub error: Option<String>,
}

#[tauri::command]
pub async fn test_engine_address(address: Option<String>) -> Result<EngineTest, AppError> {
    let address = checked_address(address)?;
    let selection = engine_select::resolve(&engine_select::Inputs::gather(address)).await;
    let endpoint = selection.endpoint.clone();
    let answer = match Endpoint::parse(&endpoint).and_then(|e| e.connect()) {
        Ok(docker) => match tokio::time::timeout(Duration::from_secs(5), docker.version()).await {
            Ok(Ok(v)) => Ok(v.version.unwrap_or_default()),
            Ok(Err(e)) => Err(engine::map_error(&endpoint, e).message),
            Err(_) => Err(format!("The engine at {endpoint} didn't answer in time.")),
        },
        Err(e) => Err(e.message),
    };
    Ok(EngineTest {
        selection,
        version: answer.as_ref().ok().cloned(),
        error: answer.err(),
    })
}

/// Runs `action` on each container concurrently; one result per id, so the UI
/// can say which failed.
#[tauri::command]
pub async fn container_action(
    state: State<'_, AppState>,
    ids: Vec<String>,
    action: ContainerAction,
) -> Result<Vec<ActionResult>, AppError> {
    let e = state.engine();
    Ok(containers::run_action(e.docker()?, e.endpoint.display(), ids, action).await)
}

#[tauri::command]
pub async fn inspect_container(
    state: State<'_, AppState>,
    id: String,
) -> Result<ContainerDetails, AppError> {
    let e = state.engine();
    let c = e
        .docker()?
        .inspect_container(&id, None)
        .await
        .map_err(|x| e.error(x))?;
    let image = c.image.clone().unwrap_or_default();
    let mut d = containers::container_details(c);
    if d.mounts.iter().any(|m| m.anonymous.is_some()) {
        let volumes = image_volumes(e.docker()?, &image).await;
        containers::set_mount_causes(&mut d, volumes.as_deref());
    }
    Ok(d)
}

/// The paths an image declares as `VOLUME`; None when it can't be read (gone).
pub async fn image_volumes(docker: &bollard::Docker, image: &str) -> Option<Vec<String>> {
    if image.is_empty() {
        return None;
    }
    let i = docker.inspect_image(image).await.ok()?;
    Some(i.config.and_then(|c| c.volumes).unwrap_or_default())
}
