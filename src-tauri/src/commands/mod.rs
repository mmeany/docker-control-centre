//! Tauri commands: the only surface the UI can call. Kept thin; logic lives in
//! modules. App-level commands are here; each section has its own submodule.

pub mod compose;
pub mod engine;
pub mod files;
pub mod resources;
pub mod streams;
pub mod window;

use crate::error::AppError;
use crate::settings::{Settings, SettingsStore, ThemePref};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};
use tokio::sync::oneshot;

pub struct AppState {
    pub settings: SettingsStore,
    /// The engine in use (read it with `engine()`). Replaced by `swap_engine`
    /// when Settings change it or Automatic finds another; change feeds
    /// subscribe to hear about it.
    pub engine_slot: tokio::sync::watch::Sender<std::sync::Arc<crate::engine::Engine>>,
    /// Held while looking for an engine, with when it last looked, so several
    /// windows' feeds don't all probe at once.
    pub looking: tokio::sync::Mutex<Option<std::time::Instant>>,
    /// Each window's change feed, by window label (see `engine::watch_engine`).
    pub watchers:
        std::sync::Mutex<std::collections::HashMap<String, tauri::async_runtime::JoinHandle<()>>>,
    /// Logs, stats and terminal output tasks.
    pub streams: crate::streams::StreamRegistry,
    /// Open terminals by session id.
    pub terminals: tokio::sync::Mutex<std::collections::HashMap<u64, streams::Terminal>>,
    /// Configured ports of containers that aren't running, by container id
    /// (`list_containers`; a container's configuration never changes).
    pub port_config: std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
}

impl AppState {
    pub fn new(settings: SettingsStore, engine: crate::engine::Engine) -> AppState {
        AppState {
            settings,
            engine_slot: tokio::sync::watch::Sender::new(std::sync::Arc::new(engine)),
            looking: Default::default(),
            watchers: Default::default(),
            streams: Default::default(),
            terminals: Default::default(),
            port_config: Default::default(),
        }
    }

    /// The engine in use now.
    pub fn engine(&self) -> std::sync::Arc<crate::engine::Engine> {
        self.engine_slot.borrow().clone()
    }

    /// Uses `selection`. Same address: only the record of how it was chosen
    /// changes (nothing restarts). Another address: `swap_engine`.
    pub async fn replace_engine(&self, selection: crate::engine_select::Selection) {
        let current = self.engine();
        if current.selection == selection {
            return;
        }
        let engine = crate::engine::Engine::new(selection);
        if current.selection.endpoint == engine.selection.endpoint {
            self.engine_slot.send_if_modified(|e| {
                *e = std::sync::Arc::new(engine);
                false
            });
        } else {
            self.swap_engine(engine).await;
        }
    }

    /// Switches to another engine: every feed hears of it, and streams and
    /// terminals (which belong to the old one) stop. Their views start again
    /// when the UI hears the switch.
    pub async fn swap_engine(&self, engine: crate::engine::Engine) {
        self.engine_slot.send_replace(std::sync::Arc::new(engine));
        self.port_config.lock().unwrap().clear();
        self.streams.stop_all();
        streams::close_all_terminals(self).await;
    }
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings.load()
}

#[tauri::command]
pub fn set_theme(state: State<'_, AppState>, theme: ThemePref) -> Result<Settings, AppError> {
    Ok(state.settings.update(|s| s.theme = theme)?)
}

/// Remembers a filter (newest first, deduplicated); returns that key's history.
#[tauri::command]
pub fn remember_filter(
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<Vec<String>, AppError> {
    let s = state.settings.update(|s| s.remember_filter(&key, &value))?;
    Ok(s.filter_history.get(&key).cloned().unwrap_or_default())
}

/// Removes one filter from the history, or all of them when `value` is null.
#[tauri::command]
pub fn forget_filter(
    state: State<'_, AppState>,
    key: String,
    value: Option<String>,
) -> Result<Vec<String>, AppError> {
    let s = state.settings.update(|s| match &value {
        Some(v) => s.forget_filter(&key, v),
        None => {
            s.filter_history.remove(&key);
        }
    })?;
    Ok(s.filter_history.get(&key).cloned().unwrap_or_default())
}

/// Stores a small JSON value under `key`; null removes it.
#[tauri::command]
pub fn set_value(
    state: State<'_, AppState>,
    key: String,
    value: serde_json::Value,
) -> Result<Settings, AppError> {
    if key.trim().is_empty() || key.len() > 200 {
        return Err(AppError::invalid(
            "Setting keys must be 1 to 200 characters",
        ));
    }
    if value.to_string().len() > 64 * 1024 {
        return Err(AppError::invalid(
            "Setting values are limited to 64 KB; keep larger data in its own file",
        ));
    }
    Ok(state.settings.update(|s| {
        if value.is_null() {
            s.values.remove(&key);
        } else {
            s.values.insert(key, value);
        }
    })?)
}

// ---------------------------------------------------------------------------
// Native dialogs (opened from Rust so the UI needs no extra plugin/permissions)

fn dialog(app: &AppHandle, title: &str) -> FileDialogBuilder<tauri::Wry> {
    let mut d = app.dialog().file().set_title(title);
    if let Some(win) = app.get_webview_window("main") {
        d = d.set_parent(&win);
    }
    d
}

/// Folder picker. None when cancelled.
#[tauri::command]
pub async fn pick_folder(app: AppHandle, title: String) -> Option<String> {
    let (tx, rx) = oneshot::channel();
    dialog(&app, &title).pick_folder(move |f| {
        let _ = tx.send(f);
    });
    rx.await
        .ok()
        .flatten()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

/// Single-file open dialog filtered to `extensions` (plus "All files").
#[tauri::command]
pub async fn pick_open_file(
    app: AppHandle,
    title: String,
    filter_name: String,
    extensions: Vec<String>,
) -> Option<String> {
    let (tx, rx) = oneshot::channel();
    let exts: Vec<&str> = extensions.iter().map(String::as_str).collect();
    dialog(&app, &title)
        .add_filter(&filter_name, &exts)
        .add_filter("All files", &["*"])
        .pick_file(move |f| {
            let _ = tx.send(f);
        });
    rx.await
        .ok()
        .flatten()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

/// The project's home: source, releases, and where bugs and feature requests go.
pub const PROJECT_URL: &str = "https://github.com/mmeany/docker-control-centre";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutInfo {
    name: String,
    version: String,
    project_url: &'static str,
    /// "windows", "macos" or "linux".
    os: &'static str,
}

/// Name and version (from tauri.conf.json), the project address and the OS.
#[tauri::command]
pub fn about_info(app: AppHandle) -> AboutInfo {
    let info = app.package_info();
    AboutInfo {
        name: app
            .config()
            .product_name
            .clone()
            .unwrap_or_else(|| info.name.clone()),
        version: info.version.to_string(),
        project_url: PROJECT_URL,
        os: match crate::engine_select::Os::current() {
            crate::engine_select::Os::Windows => "windows",
            crate::engine_select::Os::MacOs => "macos",
            crate::engine_select::Os::Linux => "linux",
        },
    }
}

/// Opens the project page in the default browser. The address is fixed here,
/// so the UI can't ask for any other.
#[tauri::command]
pub fn open_project_page() -> Result<(), AppError> {
    os_open(PROJECT_URL, false)
}

/// Hands a file, folder or web address to the OS (Explorer, `open`,
/// `xdg-open`): opens it in its default app, or with `reveal` shows a file
/// in its folder. Callers pass only paths and addresses they've checked.
pub(crate) fn os_open(target: &str, reveal: bool) -> Result<(), AppError> {
    let mut c = std::process::Command::new(if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants /select,"path" as one argument, quoted its own way.
        // Windows paths can't contain quotes.
        if reveal {
            c.raw_arg(format!("/select,\"{target}\""));
        } else {
            c.raw_arg(format!("\"{target}\""));
        }
    }
    #[cfg(not(windows))]
    {
        if reveal && cfg!(target_os = "macos") {
            c.arg("-R").arg(target);
        } else if reveal {
            c.arg(crate::compose::parent_dir(target));
        } else {
            c.arg(target);
        }
    }
    // Explorer's exit code means nothing, so only a failure to start counts.
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = c
        .spawn()
        .map_err(|e| AppError::from(format!("Couldn't open {target}: {e}")))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Save-as dialog (asks about overwriting itself). None when cancelled.
#[tauri::command]
pub async fn pick_save_file(app: AppHandle, title: String, default_name: String) -> Option<String> {
    let (tx, rx) = oneshot::channel();
    dialog(&app, &title)
        .set_file_name(crate::util::safe_file_name(&default_name))
        .save_file(move |f| {
            let _ = tx.send(f);
        });
    rx.await
        .ok()
        .flatten()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}
