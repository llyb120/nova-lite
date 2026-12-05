//! Pure-Rust host runtime context replacing Tauri's `AppHandle` / `Emitter` / `Manager`.
//!
//! Shared across `core_ops`, `lyra`, `browser`, `jianlai`, `agent_glow`, `relay`,
//! `remote`, `http_api`, `launcher`, and `dialogs`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tokio::sync::broadcast;

/// Broadcast event pushed to connected WebSocket UI clients and in-process subscribers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerEvent {
    pub event: String,
    pub payload: Value,
}

struct CoreHostInner {
    state: Arc<crate::core_ops::AppState>,
    rt: tokio::runtime::Handle,
    events: broadcast::Sender<ServerEvent>,
    ui_origin: RwLock<Option<String>>,
    extensions: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

/// Process-wide core runtime handle passed to subsystems instead of `tauri::AppHandle`.
#[derive(Clone)]
pub struct CoreHost {
    inner: Arc<CoreHostInner>,
}

impl CoreHost {
    /// Construct a `CoreHost` bound to `AppState` and a Tokio runtime handle.
    /// Automatically attaches this host to `AppState` sub-runtimes (`LyraRuntime`, `RelayManager`, etc.).
    pub fn new(state: Arc<crate::core_ops::AppState>, rt: tokio::runtime::Handle) -> Self {
        let (events, _) = broadcast::channel(2048);
        let host = Self {
            inner: Arc::new(CoreHostInner {
                state,
                rt,
                events,
                ui_origin: RwLock::new(None),
                extensions: RwLock::new(HashMap::new()),
            }),
        };
        host.inner.state.attach_host(&host);
        host
    }

    /// Borrow the shared `AppState`.
    pub fn state(&self) -> &crate::core_ops::AppState {
        &self.inner.state
    }

    /// Clone an `Arc` handle to the shared `AppState`.
    pub fn state_arc(&self) -> Arc<crate::core_ops::AppState> {
        self.inner.state.clone()
    }

    /// Borrow the Tokio runtime handle.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.inner.rt
    }

    /// Broadcast an event to WebSocket clients and in-process subscribers.
    /// Accepts both owned values and references (`&T: Serialize` via serde's blanket impl).
    pub fn emit<T: Serialize>(&self, event: &str, payload: T) {
        let value = serde_json::to_value(payload).unwrap_or(Value::Null);
        let _ = self.inner.events.send(ServerEvent {
            event: event.to_string(),
            payload: value,
        });
    }

    /// Subscribe to the broadcast event stream.
    pub fn subscribe_events(&self) -> broadcast::Receiver<ServerEvent> {
        self.inner.events.subscribe()
    }

    /// Unified data directory (respects `NOVA_DATA_DIR`, defaults to `~/.nova-lite`).
    pub fn data_dir(&self) -> PathBuf {
        self.inner.state.config_dir.clone()
    }

    /// Spawn a background async task onto the host Tokio runtime.
    pub fn spawn<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let _ = self.inner.rt.spawn(fut);
    }

    /// Spawn a background async task onto the host Tokio runtime and return its `JoinHandle`.
    pub fn spawn_handle<F>(&self, fut: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.rt.spawn(fut)
    }

    /// Spawn a blocking closure onto the host Tokio blocking thread pool.
    pub fn spawn_blocking<F, R>(&self, f: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.inner.rt.spawn_blocking(f)
    }

    /// Cancel the active turn owning the desktop (or any running turn) when the user hits Esc.
    pub fn cancel_active_turn_for_escape(&self) {
        crate::core_ops::cancel_active_turn_for_escape(self);
    }

    /// Check whether a specific thread currently has an active turn.
    pub fn is_thread_running(&self, thread_id: &str) -> bool {
        crate::core_ops::running_by_id(self.state(), thread_id)
    }

    /// Check whether any thread currently has an active turn.
    pub fn any_thread_running(&self) -> bool {
        crate::core_ops::any_session_running(self.state())
    }

    /// Record the HTTP origin of the Nova UI shell (e.g. `http://127.0.0.1:54321`)
    /// so the Chrome extension can add it to `ignoreOrigins`.
    pub fn set_ui_origin(&self, origin: String) {
        if let Ok(mut guard) = self.inner.ui_origin.write() {
            *guard = if origin.trim().is_empty() {
                None
            } else {
                Some(origin)
            };
        }
    }

    /// Return the configured Nova UI shell origin, if any.
    pub fn ui_origin(&self) -> Option<String> {
        self.inner.ui_origin.read().ok().and_then(|g| g.clone())
    }

    /// Attach typed subsystem state (e.g. `browser::EngineState`) to this host.
    pub fn manage<T: Send + Sync + 'static>(&self, value: T) {
        if let Ok(mut map) = self.inner.extensions.write() {
            map.insert(TypeId::of::<T>(), Arc::new(value));
        }
    }

    /// Retrieve typed subsystem state previously attached via [`CoreHost::manage`].
    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let map = self.inner.extensions.read().ok()?;
        let any = map.get(&TypeId::of::<T>())?.clone();
        any.downcast::<T>().ok()
    }
}

/// Resolve default data root (`NOVA_DATA_DIR` override or `~/.nova-lite`), creating it if needed.
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("NOVA_DATA_DIR").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&path);
        return path;
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            Some(PathBuf::from(format!(
                "{}{}",
                drive.to_string_lossy(),
                path.to_string_lossy()
            )))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = home.join(".nova-lite");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

// ---------------------------------------------------------------------------
// Global UI process isolation registry (accessible without holding CoreHost)
// ---------------------------------------------------------------------------

fn ui_pids_store() -> &'static Mutex<Vec<u32>> {
    static STORE: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register a Nova UI shell browser PID (e.g. Supermium `--app` process) so Jianlai and
/// Chrome handoff detection never confuse the Nova UI window with a user-controlled browser.
pub fn register_nova_ui_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    let mut guard = ui_pids_store().lock().unwrap_or_else(|e| e.into_inner());
    if !guard.contains(&pid) {
        guard.push(pid);
    }
}

/// Unregister a previously registered Nova UI shell PID.
pub fn unregister_nova_ui_pid(pid: u32) {
    let mut guard = ui_pids_store().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|&p| p != pid);
}

/// Clear all registered Nova UI shell PIDs.
pub fn clear_nova_ui_pids() {
    let mut guard = ui_pids_store().lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

/// Return whether `pid` belongs to the Nova UI shell process set.
pub fn is_nova_ui_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let guard = ui_pids_store().lock().unwrap_or_else(|e| e.into_inner());
    guard.contains(&pid)
}

/// Return a snapshot of all registered Nova UI shell PIDs.
pub fn nova_ui_pids() -> Vec<u32> {
    ui_pids_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Return the primary (first registered) Nova UI shell PID, e.g. for Win32 file dialog ownership.
pub fn primary_nova_ui_pid() -> Option<u32> {
    ui_pids_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .first()
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_pid_registry_round_trips_and_deduplicates() {
        clear_nova_ui_pids();
        assert_eq!(primary_nova_ui_pid(), None);
        assert!(!is_nova_ui_pid(0));
        register_nova_ui_pid(0);
        assert!(nova_ui_pids().is_empty());

        register_nova_ui_pid(1001);
        register_nova_ui_pid(1002);
        register_nova_ui_pid(1001);
        assert_eq!(nova_ui_pids(), vec![1001, 1002]);
        assert_eq!(primary_nova_ui_pid(), Some(1001));
        assert!(is_nova_ui_pid(1001));
        assert!(is_nova_ui_pid(1002));

        unregister_nova_ui_pid(1001);
        assert_eq!(nova_ui_pids(), vec![1002]);
        assert_eq!(primary_nova_ui_pid(), Some(1002));
        clear_nova_ui_pids();
        assert!(nova_ui_pids().is_empty());
    }
}
