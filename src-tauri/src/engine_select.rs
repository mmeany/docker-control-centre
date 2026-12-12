//! Which engine to use. An address typed in Settings wins; otherwise
//! (Automatic) DOCKER_HOST, then the current `docker context`, then the usual
//! places for this OS, tried in order (the first that answers). The rules are
//! pure functions over [`Inputs`] so every case is tested; reading the
//! environment, the docker CLI's config and pinging are thin wrappers.

use crate::engine::Endpoint;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Settings value key: the typed address; absent or null = Automatic.
pub const ADDRESS_KEY: &str = "engine.address";
/// How long one candidate gets to answer a ping.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Os {
    Windows,
    MacOs,
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// Why this engine was chosen.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Source {
    /// Typed in Settings.
    Setting,
    /// The DOCKER_HOST environment variable.
    DockerHost,
    /// The docker CLI's current context.
    Context { name: String },
    /// One of the usual places for this OS answered.
    Detected,
    /// Nothing answered: the likeliest place, while the app keeps looking.
    Fallback,
}

/// The engine in use and how it was found (shown in Settings).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub endpoint: String,
    pub source: Source,
    /// True unless an address was typed in Settings.
    pub automatic: bool,
    /// The places tried, in order (Detected and Fallback only).
    pub tried: Vec<String>,
    /// What was passed over and why ("docker context remote uses ssh://…").
    pub notes: Vec<String>,
}

impl Selection {
    /// Whether the app should keep looking while this engine is unreachable.
    pub fn keeps_looking(&self) -> bool {
        matches!(self.source, Source::Detected | Source::Fallback)
    }
}

/// The docker CLI's current context, as found on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextInfo {
    pub name: String,
    /// Its docker endpoint; None if no context of that name was found.
    pub host: Option<String>,
    /// It has TLS material, which this version can't use.
    pub tls: bool,
}

/// Everything the choice depends on.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub setting: Option<String>,
    pub docker_host: Option<String>,
    pub context: Option<ContextInfo>,
    pub home: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub os: Option<Os>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Use this address as it is (even if it doesn't answer).
    Fixed {
        address: String,
        source: Source,
        notes: Vec<String>,
    },
    /// Try these in order; the first that answers wins.
    Probe {
        candidates: Vec<String>,
        notes: Vec<String>,
    },
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// The order of precedence: Settings, DOCKER_HOST, docker context, the OS's places.
pub fn plan(i: &Inputs) -> Plan {
    if let Some(a) = non_empty(&i.setting) {
        return Plan::Fixed {
            address: a.to_string(),
            source: Source::Setting,
            notes: vec![],
        };
    }
    if let Some(a) = non_empty(&i.docker_host) {
        return Plan::Fixed {
            address: a.to_string(),
            source: Source::DockerHost,
            notes: vec![],
        };
    }
    let mut notes = vec![];
    if let Some(c) = &i.context {
        match &c.host {
            None => notes.push(format!("The docker context {} wasn't found.", c.name)),
            Some(_) if c.tls => notes.push(format!(
                "The docker context {} uses TLS, which this version doesn't support yet.",
                c.name
            )),
            Some(h) => match Endpoint::parse(h) {
                Ok(_) => {
                    return Plan::Fixed {
                        address: h.clone(),
                        source: Source::Context {
                            name: c.name.clone(),
                        },
                        notes,
                    }
                }
                Err(e) => notes.push(format!("The docker context {}: {}", c.name, e.message)),
            },
        }
    }
    Plan::Probe {
        candidates: candidates(
            i.os.unwrap_or_else(Os::current),
            non_empty(&i.home),
            non_empty(&i.xdg_runtime_dir),
        ),
        notes,
    }
}

/// The usual places for an engine on each OS, likeliest first.
pub fn candidates(os: Os, home: Option<&str>, xdg_runtime_dir: Option<&str>) -> Vec<String> {
    let home = home.map(|h| h.trim_end_matches(['/', '\\']));
    let mut v: Vec<String> = vec![];
    match os {
        Os::Windows => {
            // Docker Engine in WSL with its API on localhost, then Docker Desktop.
            v.push("tcp://localhost:2375".into());
            v.push("npipe:////./pipe/docker_engine".into());
        }
        Os::Linux => {
            v.push("unix:///var/run/docker.sock".into());
            if let Some(x) = xdg_runtime_dir {
                v.push(format!("unix://{}/docker.sock", x.trim_end_matches('/'))); // rootless
            }
            if let Some(h) = home {
                v.push(format!("unix://{h}/.docker/desktop/docker.sock")); // Docker Desktop
            }
        }
        Os::MacOs => {
            if let Some(h) = home {
                v.push(format!("unix://{h}/.docker/run/docker.sock")); // Docker Desktop
            }
            v.push("unix:///var/run/docker.sock".into());
            if let Some(h) = home {
                v.push(format!("unix://{h}/.colima/default/docker.sock"));
                v.push(format!("unix://{h}/.orbstack/run/docker.sock"));
            }
        }
    }
    v
}

/// The socket file behind a unix:// address.
fn socket_path(address: &str) -> Option<&str> {
    address.strip_prefix("unix://")
}

/// With nothing answering: the first candidate whose socket exists, else the first.
pub fn fallback<'a>(candidates: &'a [String], exists: impl Fn(&str) -> bool) -> Option<&'a String> {
    candidates
        .iter()
        .find(|c| socket_path(c).is_some_and(&exists))
        .or_else(|| candidates.first())
}

// ---------------------------------------------------------------------------
// The docker CLI's context (pure parsing, then the file reads)

/// The context in use: DOCKER_CONTEXT, else config.json's currentContext.
/// "default" means DOCKER_HOST or the built-in address, i.e. no context.
pub fn current_context_name(docker_context: Option<&str>, config_json: Option<&str>) -> Option<String> {
    let from_config = || {
        let v: serde_json::Value = serde_json::from_str(config_json?).ok()?;
        v.get("currentContext")?.as_str().map(str::to_string)
    };
    let name = docker_context
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(from_config)?;
    let name = name.trim().to_string();
    (!name.is_empty() && name != "default").then_some(name)
}

/// The docker endpoint in a context's meta.json, if it's the named context.
pub fn context_host(meta_json: &str, name: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(meta_json).ok()?;
    if v.get("Name")?.as_str()? != name {
        return None;
    }
    v.pointer("/Endpoints/docker/Host")?
        .as_str()
        .map(str::to_string)
}

/// Where the docker CLI keeps its config: DOCKER_CONFIG, else ~/.docker.
fn docker_config_dir(docker_config: Option<String>, home: Option<&str>) -> Option<PathBuf> {
    docker_config
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| Path::new(h).join(".docker")))
}

/// Finds the current context under the config folder. Contexts live in
/// `contexts/meta/<hash of name>/meta.json`; matching on Name avoids the hash.
fn read_context(config_dir: &Path, docker_context: Option<&str>) -> Option<ContextInfo> {
    let config = std::fs::read_to_string(config_dir.join("config.json")).ok();
    let name = current_context_name(docker_context, config.as_deref())?;
    let mut found = ContextInfo {
        name: name.clone(),
        host: None,
        tls: false,
    };
    let meta = config_dir.join("contexts").join("meta");
    for dir in std::fs::read_dir(meta).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(dir.path().join("meta.json")) else {
            continue;
        };
        if let Some(host) = context_host(&text, &name) {
            found.host = Some(host);
            found.tls = config_dir
                .join("contexts")
                .join("tls")
                .join(dir.file_name())
                .join("docker")
                .exists();
            break;
        }
    }
    Some(found)
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

impl Inputs {
    /// This machine's environment, with `setting` from Settings.
    pub fn gather(setting: Option<String>) -> Inputs {
        let home = env("HOME").or_else(|| env("USERPROFILE"));
        let context = docker_config_dir(env("DOCKER_CONFIG"), home.as_deref())
            .and_then(|d| read_context(&d, env("DOCKER_CONTEXT").as_deref()));
        Inputs {
            setting,
            docker_host: env("DOCKER_HOST"),
            context,
            home,
            xdg_runtime_dir: env("XDG_RUNTIME_DIR"),
            os: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Choosing (pings the candidates)

/// Whether an engine answers at `address` within the probe time.
pub async fn answers(address: &str) -> bool {
    let Ok(docker) = Endpoint::parse(address).and_then(|e| e.connect()) else {
        return false;
    };
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, docker.ping()).await,
        Ok(Ok(_))
    )
}

fn socket_exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Works out the engine: a fixed address as it is, else the first candidate
/// that answers (all are pinged at once; a missing socket file isn't tried).
pub async fn resolve(i: &Inputs) -> Selection {
    let automatic = non_empty(&i.setting).is_none();
    match plan(i) {
        Plan::Fixed {
            address,
            source,
            notes,
        } => Selection {
            endpoint: address,
            source,
            automatic,
            tried: vec![],
            notes,
        },
        Plan::Probe { candidates, notes } => {
            let tried: Vec<&String> = candidates
                .iter()
                .filter(|c| socket_path(c).is_none_or(socket_exists))
                .collect();
            let results = futures_util::future::join_all(tried.iter().map(|c| answers(c))).await;
            let winner = tried.iter().zip(results).find(|(_, ok)| *ok).map(|(c, _)| *c);
            let (endpoint, source) = match winner {
                Some(c) => (c.clone(), Source::Detected),
                None => (
                    fallback(&candidates, socket_exists).cloned().unwrap_or_default(),
                    Source::Fallback,
                ),
            };
            Selection {
                endpoint,
                source,
                automatic,
                tried: candidates,
                notes,
            }
        }
    }
}

/// Without pinging (integration tests): a fixed address, else the fallback.
#[cfg(all(test, feature = "integration"))]
pub fn pick_without_ping(i: &Inputs) -> String {
    match plan(i) {
        Plan::Fixed { address, .. } => address,
        Plan::Probe { candidates, .. } => fallback(&candidates, socket_exists)
            .cloned()
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux() -> Inputs {
        Inputs {
            home: Some("/home/me".into()),
            xdg_runtime_dir: Some("/run/user/1000".into()),
            os: Some(Os::Linux),
            ..Default::default()
        }
    }

    fn ctx(name: &str, host: Option<&str>, tls: bool) -> Option<ContextInfo> {
        Some(ContextInfo {
            name: name.into(),
            host: host.map(str::to_string),
            tls,
        })
    }

    fn fixed(address: &str, source: Source) -> Plan {
        Plan::Fixed {
            address: address.into(),
            source,
            notes: vec![],
        }
    }

    #[test]
    fn setting_beats_docker_host_beats_context() {
        let mut i = linux();
        i.setting = Some(" tcp://box:2375 ".into());
        i.docker_host = Some("unix:///x.sock".into());
        i.context = ctx("desktop-linux", Some("unix:///d.sock"), false);
        assert_eq!(plan(&i), fixed("tcp://box:2375", Source::Setting));
        i.setting = Some("  ".into());
        assert_eq!(plan(&i), fixed("unix:///x.sock", Source::DockerHost));
        i.docker_host = None;
        assert_eq!(
            plan(&i),
            fixed(
                "unix:///d.sock",
                Source::Context {
                    name: "desktop-linux".into()
                }
            )
        );
    }

    #[test]
    fn unusable_contexts_fall_through_to_probing_with_a_note() {
        for (c, note) in [
            (ctx("gone", None, false), "The docker context gone wasn't found."),
            (
                ctx("secure", Some("tcp://box:2376"), true),
                "The docker context secure uses TLS, which this version doesn't support yet.",
            ),
        ] {
            let mut i = linux();
            i.context = c;
            match plan(&i) {
                Plan::Probe { notes, candidates } => {
                    assert_eq!(notes, vec![note.to_string()]);
                    assert_eq!(candidates[0], "unix:///var/run/docker.sock");
                }
                p => panic!("expected probing, got {p:?}"),
            }
        }
        let mut i = linux();
        i.context = ctx("remote", Some("ssh://me@box"), false);
        let Plan::Probe { notes, .. } = plan(&i) else {
            panic!("expected probing")
        };
        assert!(notes[0].starts_with("The docker context remote: "), "{notes:?}");
        assert!(notes[0].contains("SSH"), "{notes:?}");
    }

    #[test]
    fn candidates_per_os() {
        assert_eq!(
            candidates(Os::Windows, Some("C:\\Users\\me"), None),
            ["tcp://localhost:2375", "npipe:////./pipe/docker_engine"]
        );
        assert_eq!(
            candidates(Os::Linux, Some("/home/me/"), Some("/run/user/1000")),
            [
                "unix:///var/run/docker.sock",
                "unix:///run/user/1000/docker.sock",
                "unix:///home/me/.docker/desktop/docker.sock"
            ]
        );
        assert_eq!(
            candidates(Os::Linux, None, None),
            ["unix:///var/run/docker.sock"]
        );
        assert_eq!(
            candidates(Os::MacOs, Some("/Users/me"), None),
            [
                "unix:///Users/me/.docker/run/docker.sock",
                "unix:///var/run/docker.sock",
                "unix:///Users/me/.colima/default/docker.sock",
                "unix:///Users/me/.orbstack/run/docker.sock"
            ]
        );
    }

    #[test]
    fn fallback_prefers_an_existing_socket() {
        let c = candidates(Os::Linux, Some("/home/me"), Some("/run/user/1000"));
        assert_eq!(
            fallback(&c, |p| p == "/run/user/1000/docker.sock").unwrap(),
            "unix:///run/user/1000/docker.sock"
        );
        assert_eq!(fallback(&c, |_| false).unwrap(), "unix:///var/run/docker.sock");
        let w = candidates(Os::Windows, None, None);
        assert_eq!(fallback(&w, |_| true).unwrap(), "tcp://localhost:2375");
        assert_eq!(fallback(&[], |_| true), None);
    }

    #[test]
    fn current_context_from_env_or_config() {
        let config = r#"{"auths":{},"currentContext":"desktop-linux"}"#;
        assert_eq!(current_context_name(None, Some(config)).as_deref(), Some("desktop-linux"));
        assert_eq!(current_context_name(Some("colima"), Some(config)).as_deref(), Some("colima"));
        assert_eq!(current_context_name(Some(" "), Some(config)).as_deref(), Some("desktop-linux"));
        assert_eq!(current_context_name(Some("default"), Some(config)), None);
        assert_eq!(current_context_name(None, Some(r#"{"auths":{}}"#)), None);
        assert_eq!(current_context_name(None, Some("not json")), None);
        assert_eq!(current_context_name(None, None), None);
    }

    #[test]
    fn context_host_matches_on_name() {
        let meta = r#"{"Name":"desktop-linux","Metadata":{},"Endpoints":{"docker":{"Host":"unix:///home/me/.docker/desktop/docker.sock","SkipTLSVerify":false}}}"#;
        assert_eq!(
            context_host(meta, "desktop-linux").as_deref(),
            Some("unix:///home/me/.docker/desktop/docker.sock")
        );
        assert_eq!(context_host(meta, "colima"), None);
        assert_eq!(context_host(r#"{"Name":"x","Endpoints":{}}"#, "x"), None);
        assert_eq!(context_host("{", "x"), None);
    }

    #[test]
    fn reads_a_context_from_disk() {
        let dir = std::env::temp_dir().join(format!("dcc-ctx-{}", std::process::id()));
        let meta = dir.join("contexts/meta/abc123");
        std::fs::create_dir_all(&meta).unwrap();
        std::fs::create_dir_all(dir.join("contexts/meta/other")).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"currentContext":"colima"}"#).unwrap();
        std::fs::write(
            dir.join("contexts/meta/other/meta.json"),
            r#"{"Name":"desktop-linux","Endpoints":{"docker":{"Host":"unix:///d.sock"}}}"#,
        )
        .unwrap();
        std::fs::write(
            meta.join("meta.json"),
            r#"{"Name":"colima","Endpoints":{"docker":{"Host":"unix:///c.sock"}}}"#,
        )
        .unwrap();
        let c = read_context(&dir, None).unwrap();
        assert_eq!(c.host.as_deref(), Some("unix:///c.sock"));
        assert!(!c.tls);
        std::fs::create_dir_all(dir.join("contexts/tls/abc123/docker")).unwrap();
        assert!(read_context(&dir, None).unwrap().tls);
        let missing = read_context(&dir, Some("nope")).unwrap();
        assert_eq!(missing.host, None);
        assert_eq!(read_context(&dir, Some("default")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn resolve_uses_a_fixed_address_without_probing() {
        // (Probing depends on what's running on the machine, so it's checked
        // through `fallback` above and against a real engine.)
        let mut i = linux();
        i.setting = Some("tcp://box:2375".into());
        let s = resolve(&i).await;
        assert_eq!(s.endpoint, "tcp://box:2375");
        assert_eq!(s.source, Source::Setting);
        assert!(!s.automatic && !s.keeps_looking());
        i.setting = None;
        i.docker_host = Some("unix:///x.sock".into());
        let s = resolve(&i).await;
        assert_eq!(s.source, Source::DockerHost);
        assert!(s.automatic && !s.keeps_looking());
    }

    #[test]
    fn selection_serialises_for_the_ui() {
        let s = Selection {
            endpoint: "unix:///d.sock".into(),
            source: Source::Context {
                name: "desktop-linux".into(),
            },
            automatic: true,
            tried: vec![],
            notes: vec![],
        };
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({
                "endpoint": "unix:///d.sock",
                "source": { "kind": "context", "name": "desktop-linux" },
                "automatic": true,
                "tried": [],
                "notes": []
            })
        );
    }
}

/// Against this machine's engine (`cargo test --features integration`):
/// Automatic finds it as the app would at start-up.
#[cfg(all(test, feature = "integration"))]
mod integration {
    use super::*;

    #[tokio::test]
    async fn automatic_finds_this_machines_engine() {
        let s = resolve(&Inputs::gather(None)).await;
        assert_ne!(s.source, Source::Fallback, "nothing answered: {s:?}");
        assert!(answers(&s.endpoint).await, "{s:?}");
        eprintln!("found {} ({:?})", s.endpoint, s.source);
        // An address in Settings wins, even one that doesn't answer.
        let typed = resolve(&Inputs::gather(Some("tcp://localhost:1".into()))).await;
        assert_eq!(typed.endpoint, "tcp://localhost:1");
        assert!(!answers(&typed.endpoint).await);
    }
}
