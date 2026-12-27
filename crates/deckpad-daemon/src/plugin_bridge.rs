//! Bridge trait between `deckpad-daemon` and the Stream Deck `.sdPlugin` runtime host.
//!
//! `DaemonState` holds a `Box<dyn PluginRuntime>` defaulting to [`EmptyPluginRuntime`],
//! allowing the daemon binary to attach the live WebSocket `PluginHost` while keeping
//! daemon execution and IPC dispatch testable with [`MockPluginRuntime`].

use deckpad_core::ipc::{IpcPluginInfo, IpcPluginKeyState};
use deckpad_streamdeck::PluginHost;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Live [`PluginRuntime`] backed by [`deckpad_streamdeck::PluginHost`] (localhost WebSocket SDK v2/v3).
pub struct LivePluginRuntime {
    host: PluginHost,
}

impl LivePluginRuntime {
    pub fn start_default() -> Result<Self, String> {
        let host = PluginHost::new().map_err(|err| err.to_string())?;
        Ok(Self { host })
    }

    pub fn port(&self) -> u16 {
        self.host.port()
    }
}

impl PluginRuntime for LivePluginRuntime {
    fn list_plugins(&self) -> Vec<IpcPluginInfo> {
        self.host.list_plugins()
    }

    fn rescan_plugins(&mut self) -> Result<Vec<IpcPluginInfo>, String> {
        Ok(self.host.rescan_plugins())
    }

    fn install_plugin(&mut self, source_path: &Path) -> Result<IpcPluginInfo, String> {
        self.host
            .install_plugin(source_path)
            .map_err(|err| err.to_string())
    }

    fn start_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        self.host
            .start_plugin(plugin_id)
            .map_err(|err| err.to_string())
    }

    fn stop_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        self.host
            .stop_plugin(plugin_id)
            .map_err(|err| err.to_string())
    }

    fn trigger_action(
        &mut self,
        action_uuid: &str,
        context: &str,
        settings: serde_json::Value,
        is_key_up: bool,
    ) -> Result<(), String> {
        let res = if is_key_up {
            self.host
                .send_key_up(action_uuid, context, "deckpad", 0, 0, settings, 0)
        } else {
            self.host
                .send_key_down(action_uuid, context, "deckpad", 0, 0, settings, 0)
        };
        res.map_err(|err| err.to_string())
    }

    fn key_states(&self) -> Vec<IpcPluginKeyState> {
        self.host.plugin_key_states()
    }
}

/// Runtime interface for managing installed Stream Deck `.sdPlugin` bundles and dispatching actions.
pub trait PluginRuntime: Send + Sync {
    /// List all discovered `.sdPlugin` bundles and their current runtime status.
    fn list_plugins(&self) -> Vec<IpcPluginInfo>;

    /// Rescan plugin directories on disk for newly added/removed bundles.
    fn rescan_plugins(&mut self) -> Result<Vec<IpcPluginInfo>, String>;

    /// Install a `.sdPlugin` directory or `.streamDeckPlugin` archive from `source_path`.
    fn install_plugin(&mut self, source_path: &Path) -> Result<IpcPluginInfo, String>;

    /// Start an installed plugin process under the WebSocket host.
    fn start_plugin(&mut self, plugin_id: &str) -> Result<(), String>;

    /// Stop a running plugin process.
    fn stop_plugin(&mut self, plugin_id: &str) -> Result<(), String>;

    /// Dispatch a `keyDown` or `keyUp` event to a plugin action.
    fn trigger_action(
        &mut self,
        action_uuid: &str,
        context: &str,
        settings: serde_json::Value,
        is_key_up: bool,
    ) -> Result<(), String>;

    /// Query dynamic key visual overrides (title, state, alert/ok) pushed by running plugins.
    fn key_states(&self) -> Vec<IpcPluginKeyState>;
}

/// Default empty runtime used before a live `PluginHost` is attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyPluginRuntime;

impl PluginRuntime for EmptyPluginRuntime {
    fn list_plugins(&self) -> Vec<IpcPluginInfo> {
        Vec::new()
    }

    fn rescan_plugins(&mut self) -> Result<Vec<IpcPluginInfo>, String> {
        Ok(Vec::new())
    }

    fn install_plugin(&mut self, _source_path: &Path) -> Result<IpcPluginInfo, String> {
        Err("plugin host not attached".into())
    }

    fn start_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        Err(format!("plugin not found: {plugin_id}"))
    }

    fn stop_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        Err(format!("plugin not found: {plugin_id}"))
    }

    fn trigger_action(
        &mut self,
        action_uuid: &str,
        _context: &str,
        _settings: serde_json::Value,
        _is_key_up: bool,
    ) -> Result<(), String> {
        Err(format!("plugin host not attached for action: {action_uuid}"))
    }

    fn key_states(&self) -> Vec<IpcPluginKeyState> {
        Vec::new()
    }
}

/// Recorded action invocation captured by [`MockPluginRuntime`].
#[derive(Debug, Clone, PartialEq)]
pub struct TriggeredPluginAction {
    pub action_uuid: String,
    pub context: String,
    pub settings: serde_json::Value,
    pub is_key_up: bool,
}

#[derive(Debug, Default)]
struct MockPluginState {
    plugins: Vec<IpcPluginInfo>,
    key_states: Vec<IpcPluginKeyState>,
    triggered: Vec<TriggeredPluginAction>,
    installed_sources: Vec<PathBuf>,
    rescan_count: usize,
}

/// In-memory [`PluginRuntime`] implementation for unit tests.
///
/// Cheaply cloneable via an internal `Arc<Mutex<_>>` so tests can attach one clone
/// to [`crate::state::DaemonState`] and inspect recorded calls from another.
#[derive(Debug, Clone, Default)]
pub struct MockPluginRuntime {
    inner: Arc<Mutex<MockPluginState>>,
}

impl MockPluginRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_plugins(plugins: Vec<IpcPluginInfo>) -> Self {
        let runtime = Self::new();
        runtime.lock().plugins = plugins;
        runtime
    }

    pub fn set_key_states(&self, states: Vec<IpcPluginKeyState>) {
        self.lock().key_states = states;
    }

    pub fn triggered_actions(&self) -> Vec<TriggeredPluginAction> {
        self.lock().triggered.clone()
    }

    pub fn installed_sources(&self) -> Vec<PathBuf> {
        self.lock().installed_sources.clone()
    }

    pub fn rescan_count(&self) -> usize {
        self.lock().rescan_count
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockPluginState> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl PluginRuntime for MockPluginRuntime {
    fn list_plugins(&self) -> Vec<IpcPluginInfo> {
        self.lock().plugins.clone()
    }

    fn rescan_plugins(&mut self) -> Result<Vec<IpcPluginInfo>, String> {
        let mut guard = self.lock();
        guard.rescan_count += 1;
        Ok(guard.plugins.clone())
    }

    fn install_plugin(&mut self, source_path: &Path) -> Result<IpcPluginInfo, String> {
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("invalid plugin path: {}", source_path.display()))?
            .to_string();
        let info = IpcPluginInfo {
            id: stem.clone(),
            name: stem,
            author: "Test Author".into(),
            version: "1.0.0".into(),
            description: "Mock installed plugin".into(),
            category: Some("Test".into()),
            path: source_path.to_path_buf(),
            sdk_version: 2,
            running: false,
            encrypted: false,
            error: None,
            actions: Vec::new(),
        };
        let mut guard = self.lock();
        guard.installed_sources.push(source_path.to_path_buf());
        if let Some(existing) = guard.plugins.iter_mut().find(|p| p.id == info.id) {
            *existing = info.clone();
        } else {
            guard.plugins.push(info.clone());
        }
        Ok(info)
    }

    fn start_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        let mut guard = self.lock();
        let plugin = guard
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| format!("plugin not found: {plugin_id}"))?;
        plugin.running = true;
        Ok(())
    }

    fn stop_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        let mut guard = self.lock();
        let plugin = guard
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| format!("plugin not found: {plugin_id}"))?;
        plugin.running = false;
        Ok(())
    }

    fn trigger_action(
        &mut self,
        action_uuid: &str,
        context: &str,
        settings: serde_json::Value,
        is_key_up: bool,
    ) -> Result<(), String> {
        self.lock().triggered.push(TriggeredPluginAction {
            action_uuid: action_uuid.to_string(),
            context: context.to_string(),
            settings,
            is_key_up,
        });
        Ok(())
    }

    fn key_states(&self) -> Vec<IpcPluginKeyState> {
        self.lock().key_states.clone()
    }
}
