use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static EPHEMERAL_APP_COUNTER: AtomicU64 = AtomicU64::new(0);

use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, ProtocolError,
    ProtocolKind, RemoteFs, SettingsStore, ShellSession, TerminalSize, TerminalTarget,
    build_local_launch_spec, parse_quick_uri,
};
use rtermx_desktop::{
    DesktopPluginDownloader, DetectedTerminal, SystemTerminalLauncher, TerminalLauncher,
    build_desktop_registry, detect_installed_terminals, launch_profile_in_terminal,
};
use rtermx_plugins::{PluginDownloader, PluginInstallStatus, PluginManager, current_target_triple};
use rtermx_protocols::{BackendStatus, LocalFs, ProtocolRegistry, describe_protocol_with_plugins};
use rtermx_terminal::WakeCallback;
use unicode_width::UnicodeWidthChar;

use crate::form::{ConnectionDraft, CustomTerminalDraft};
use crate::session_tab::{TabKind, WorkspaceTab, format_bytes};
use crate::theme::ThemePalette;

/// Filter selection for the connection sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolFilter {
    #[default]
    All,
    Only(ProtocolKind),
}

impl ProtocolFilter {
    pub const fn as_option(self) -> Option<ProtocolKind> {
        match self {
            Self::All => None,
            Self::Only(kind) => Some(kind),
        }
    }
}

/// Active keyboard input target within the GPUI workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedTarget {
    #[default]
    None,
    QuickUri,
    SidebarSearch,
    TerminalViewport,
    TerminalCommand,
    ProfileName,
    ProfileGroup,
    ProfileHost,
    ProfilePort,
    ProfileUsername,
    ProfileKeyPath,
    ProfileJumpHost,
    ProfileRemotePath,
    ProfileSmbShare,
    ProfileSmbDomain,
    ProfileS3Bucket,
    ProfileS3Region,
    ProfileS3Endpoint,
    ProfileS3Prefix,
    ProfileLocalShell,
    ProfileLocalCwd,
    CustomTermId,
    CustomTermName,
    CustomTermProgram,
    CustomTermBaseArgs,
    CustomTermCwdArgs,
    CustomTermExecArgs,
    PluginCatalogUrl,
    PluginLocalDir,
}

/// Main `rtermx` desktop application view built with **GPUI**.
pub struct RtermxApp {
    store: ProfileStore,
    settings: SettingsStore,
    plugin_manager: Arc<Mutex<PluginManager>>,
    registry: ProtocolRegistry,
    launcher: Arc<dyn TerminalLauncher>,
    downloader: Arc<dyn PluginDownloader>,
    detected_terminals: Vec<DetectedTerminal>,
    filter: ProtocolFilter,
    search_query: String,
    quick_uri: String,
    tabs: Vec<WorkspaceTab>,
    active_tab: Option<usize>,
    next_tab_id: u64,
    draft: ConnectionDraft,
    show_new_profile_modal: bool,
    custom_term_draft: CustomTerminalDraft,
    plugin_catalog_url_input: String,
    plugin_local_dir_input: String,
    focus_handle: FocusHandle,
    focused_target: FocusedTarget,
    pty_dirty: Arc<AtomicBool>,
    resolved_terminal_font: String,
    status_message: String,
}

impl RtermxApp {
    /// Creates an application backed by explicit stores and injectable runtime dependencies
    /// (ideal for headless GPUI integration tests).
    pub fn with_dependencies(
        store: ProfileStore,
        settings: SettingsStore,
        plugin_manager: Arc<Mutex<PluginManager>>,
        launcher: Arc<dyn TerminalLauncher>,
        downloader: Arc<dyn PluginDownloader>,
        cx: &mut Context<Self>,
    ) -> Self {
        let registry = build_desktop_registry(Arc::clone(&plugin_manager));
        let detected_terminals = detect_installed_terminals(&settings.settings().all_terminals());
        let pty_dirty = Arc::new(AtomicBool::new(false));
        let focus_handle = cx.focus_handle();
        let available_fonts = cx.text_system().all_font_names();
        let resolved_terminal_font = resolve_terminal_font_family(
            &settings.settings().embedded_font_family,
            &available_fonts,
        );

        // Background repaint pump for live PTY output (~60fps check, notifies ONLY when dirty).
        let dirty_flag = Arc::clone(&pty_dirty);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                if dirty_flag.swap(false, Ordering::AcqRel) {
                    let updated = this.update(cx, |_, cx| {
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();

        Self {
            store,
            settings,
            plugin_manager,
            registry,
            launcher,
            downloader,
            detected_terminals,
            filter: ProtocolFilter::All,
            search_query: String::new(),
            quick_uri: String::new(),
            tabs: Vec::new(),
            active_tab: None,
            next_tab_id: 1,
            draft: ConnectionDraft::default(),
            show_new_profile_modal: false,
            custom_term_draft: CustomTerminalDraft::ghostty_example(),
            plugin_catalog_url_input: String::new(),
            plugin_local_dir_input: String::new(),
            focus_handle,
            focused_target: FocusedTarget::None,
            pty_dirty,
            resolved_terminal_font,
            status_message:
                "Ready — GPUI desktop workspace | Custom Terminals (Ghostty) | On-Demand Plugins (SFTP/SMB/S3)"
                    .to_string(),
        }
    }

    /// Creates an in-memory application instance using real system terminal launcher & downloader.
    pub fn new(store: ProfileStore, cx: &mut Context<Self>) -> Self {
        let settings = SettingsStore::new_in_memory();
        let seq = EPHEMERAL_APP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_base =
            std::env::temp_dir().join(format!("rtermx-mem-plugins-{}-{seq}", std::process::id()));
        let plugin_manager = Arc::new(Mutex::new(PluginManager::new(
            tmp_base.join("installed"),
            tmp_base.join("plugins.toml"),
        )));
        Self::with_dependencies(
            store,
            settings,
            plugin_manager,
            Arc::new(SystemTerminalLauncher),
            Arc::new(DesktopPluginDownloader),
            cx,
        )
    }

    /// Loads persisted profiles, settings, and plugins from platform-standard config/data dirs.
    pub fn load_default(cx: &mut Context<Self>) -> Self {
        let mut startup_note: Option<String> = None;
        let store = match ProfileStore::default_config_path() {
            Some(path) => match ProfileStore::load_or_default(&path) {
                Ok(store) => store,
                Err(err) => {
                    startup_note = Some(format!(
                        "Loaded starter profiles (could not read {}: {err})",
                        path.display()
                    ));
                    ProfileStore::with_starter_profiles()
                }
            },
            None => ProfileStore::with_starter_profiles(),
        };

        let settings = match SettingsStore::default_settings_path() {
            Some(path) => SettingsStore::load_or_default(&path)
                .unwrap_or_else(|_| SettingsStore::new_in_memory()),
            None => SettingsStore::new_in_memory(),
        };

        let plugin_manager = Arc::new(Mutex::new(PluginManager::load_default()));
        let mut app = Self::with_dependencies(
            store,
            settings,
            plugin_manager,
            Arc::new(SystemTerminalLauncher),
            Arc::new(DesktopPluginDownloader),
            cx,
        );
        if let Some(note) = startup_note {
            app.status_message = note;
        }
        app
    }

    pub fn store(&self) -> &ProfileStore {
        &self.store
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    pub fn plugin_manager(&self) -> &Arc<Mutex<PluginManager>> {
        &self.plugin_manager
    }

    pub fn detected_terminals(&self) -> &[DetectedTerminal] {
        &self.detected_terminals
    }

    pub fn tabs(&self) -> &[WorkspaceTab] {
        &self.tabs
    }

    pub fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.active_tab.and_then(|idx| self.tabs.get(idx))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut WorkspaceTab> {
        self.active_tab.and_then(|idx| self.tabs.get_mut(idx))
    }

    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    pub fn is_dark_mode(&self) -> bool {
        self.settings.settings().dark_mode
    }

    pub fn filter(&self) -> ProtocolFilter {
        self.filter
    }

    pub fn focused_target(&self) -> FocusedTarget {
        self.focused_target
    }

    pub fn set_focused_target(&mut self, target: FocusedTarget) {
        self.focused_target = target;
    }

    pub fn is_new_profile_modal_open(&self) -> bool {
        self.show_new_profile_modal
    }

    pub fn draft_mut(&mut self) -> &mut ConnectionDraft {
        &mut self.draft
    }

    pub fn custom_term_draft_mut(&mut self) -> &mut CustomTerminalDraft {
        &mut self.custom_term_draft
    }

    pub fn set_filter(&mut self, filter: ProtocolFilter) {
        self.filter = filter;
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
    }

    pub fn set_quick_uri(&mut self, uri: impl Into<String>) {
        self.quick_uri = uri.into();
    }

    pub fn toggle_theme(&mut self) {
        let next = !self.settings.settings().dark_mode;
        self.settings.settings_mut().dark_mode = next;
        self.persist_settings();
    }

    pub fn set_default_terminal(&mut self, target: TerminalTarget) {
        match self.settings.set_default_terminal(target.clone()) {
            Ok(()) => {
                self.status_message = match &target {
                    TerminalTarget::Embedded => {
                        "Default terminal set to Built-in GPUI Terminal".to_string()
                    }
                    TerminalTarget::External { terminal_id } => {
                        let label = self
                            .settings
                            .settings()
                            .find_terminal(terminal_id)
                            .map(|t| t.name)
                            .unwrap_or_else(|| terminal_id.clone());
                        format!("Default terminal set to external '{label}'")
                    }
                };
                self.persist_settings();
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn save_custom_terminal_draft(&mut self) -> bool {
        match self.custom_term_draft.build_terminal() {
            Ok(term) => {
                let name = term.name.clone();
                let id = term.id.clone();
                match self.settings.upsert_custom_terminal(term) {
                    Ok(()) => {
                        self.custom_term_draft = CustomTerminalDraft::ghostty_example();
                        self.refresh_detected_terminals();
                        self.persist_settings();
                        self.status_message = format!("Saved custom terminal '{name}' (id: {id})");
                        true
                    }
                    Err(err) => {
                        self.custom_term_draft.error = Some(err.to_string());
                        false
                    }
                }
            }
            Err(err) => {
                self.custom_term_draft.error = Some(err.to_string());
                false
            }
        }
    }

    pub fn remove_custom_terminal(&mut self, id: &str) {
        match self.settings.remove_custom_terminal(id) {
            Ok(removed) => {
                self.refresh_detected_terminals();
                self.persist_settings();
                self.status_message = format!("Removed custom terminal '{}'", removed.name);
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn refresh_detected_terminals(&mut self) {
        self.detected_terminals =
            detect_installed_terminals(&self.settings.settings().all_terminals());
    }

    pub fn open_new_profile_modal(&mut self, protocol: Option<ProtocolKind>) {
        self.draft = ConnectionDraft::for_protocol(
            protocol
                .or_else(|| self.filter.as_option())
                .unwrap_or(ProtocolKind::Ssh),
        );
        self.show_new_profile_modal = true;
        self.focused_target = FocusedTarget::ProfileName;
    }

    pub fn close_new_profile_modal(&mut self) {
        self.show_new_profile_modal = false;
        self.focused_target = FocusedTarget::None;
    }

    pub fn save_new_profile(&mut self) -> bool {
        match self.draft.build_profile(&self.store) {
            Ok(profile) => {
                let name = profile.name.clone();
                match self.store.add(profile) {
                    Ok(()) => {
                        self.draft.error = None;
                        self.show_new_profile_modal = false;
                        self.focused_target = FocusedTarget::None;
                        self.status_message = format!("Saved profile '{name}'");
                        self.persist_store();
                        true
                    }
                    Err(err) => {
                        self.draft.error = Some(err.to_string());
                        false
                    }
                }
            }
            Err(err) => {
                self.draft.error = Some(err.to_string());
                false
            }
        }
    }

    pub fn delete_profile(&mut self, id: &str) {
        match self.store.remove(id) {
            Ok(removed) => {
                self.status_message = format!("Deleted profile '{}'", removed.name);
                self.persist_store();
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn make_wake(&self) -> WakeCallback {
        let dirty = Arc::clone(&self.pty_dirty);
        Arc::new(move || {
            dirty.store(true, Ordering::Release);
        })
    }

    /// Opens a profile respecting custom terminal settings (for Local/SSH) and dynamic plugin
    /// availability (for SFTP/SMB/S3).
    pub fn open_profile(&mut self, profile: ConnectionProfile) {
        match &profile.config {
            ConnectionConfig::LocalTerminal(cfg) => {
                let effective = self
                    .settings
                    .settings()
                    .resolve_effective_terminal(cfg.terminal_target.as_ref());
                match effective {
                    TerminalTarget::Embedded => {
                        self.open_embedded_local_terminal(profile.name, cfg.clone());
                    }
                    TerminalTarget::External { terminal_id } => {
                        self.launch_in_external_terminal(&profile, &terminal_id);
                    }
                }
            }
            ConnectionConfig::Ssh(cfg) => {
                let effective = self
                    .settings
                    .settings()
                    .resolve_effective_terminal(cfg.terminal_target.as_ref());
                match effective {
                    TerminalTarget::External { terminal_id } => {
                        self.launch_in_external_terminal(&profile, &terminal_id);
                    }
                    TerminalTarget::Embedded => {
                        let id = self.alloc_tab_id();
                        let endpoint = profile.endpoint_summary();
                        let tab = WorkspaceTab::open_remote_profile(id, profile, None);
                        self.tabs.push(tab);
                        self.active_tab = Some(self.tabs.len() - 1);
                        self.reconcile_focus_for_active_tab();
                        self.status_message = format!("Opened {endpoint}");
                    }
                }
            }
            ConnectionConfig::Sftp(_) | ConnectionConfig::Smb(_) | ConnectionConfig::S3(_) => {
                let id = self.alloc_tab_id();
                match self.registry.open_remote_fs(&profile) {
                    Ok(remote_fs) => {
                        let badge = format!("{} PLUGIN", profile.kind().short_label());
                        let title = profile.name.clone();
                        let endpoint = profile.endpoint_summary();
                        let tab = WorkspaceTab::open_file_browser(id, title, badge, remote_fs);
                        self.tabs.push(tab);
                        self.active_tab = Some(self.tabs.len() - 1);
                        self.reconcile_focus_for_active_tab();
                        self.status_message = format!("Connected to {endpoint} via plugin");
                    }
                    Err(ProtocolError::PluginRequired { plugin_id, .. }) => {
                        let endpoint = profile.endpoint_summary();
                        let tab =
                            WorkspaceTab::open_remote_profile(id, profile, Some(plugin_id.clone()));
                        self.tabs.push(tab);
                        self.active_tab = Some(self.tabs.len() - 1);
                        self.reconcile_focus_for_active_tab();
                        self.status_message = format!(
                            "Opened {endpoint} — install plugin '{plugin_id}' on demand to browse"
                        );
                    }
                    Err(err) => {
                        let mut tab = WorkspaceTab::open_remote_profile(id, profile, None);
                        if let TabKind::RemoteProfile { last_error, .. } = &mut tab.kind {
                            *last_error = Some(err.to_string());
                        }
                        self.tabs.push(tab);
                        self.active_tab = Some(self.tabs.len() - 1);
                        self.reconcile_focus_for_active_tab();
                        self.status_message = format!("Plugin connection failed: {err}");
                    }
                }
            }
        }
    }

    /// Always opens a local terminal inside an embedded GPUI tab (regardless of external default).
    pub fn open_embedded_local_terminal(&mut self, title: String, cfg: LocalTerminalConfig) {
        let id = self.alloc_tab_id();
        match WorkspaceTab::open_local_terminal(id, title.clone(), cfg, Some(self.make_wake())) {
            Ok(tab) => {
                self.tabs.push(tab);
                self.active_tab = Some(self.tabs.len() - 1);
                self.focused_target = FocusedTarget::TerminalViewport;
                self.status_message = format!("Opened embedded local terminal '{title}'");
            }
            Err(err) => {
                self.status_message = format!("Failed to open terminal: {err}");
            }
        }
    }

    /// Launches a Local Terminal or SSH profile inside a specific external/custom terminal
    /// (such as Ghostty).
    pub fn launch_in_external_terminal(&mut self, profile: &ConnectionProfile, terminal_id: &str) {
        let Some(terminal) = self.settings.settings().find_terminal(terminal_id) else {
            self.status_message = format!("External terminal '{terminal_id}' is not configured");
            return;
        };
        match launch_profile_in_terminal(profile, &terminal, self.launcher.as_ref()) {
            Ok(spec) => {
                self.status_message = format!(
                    "Launched '{}' in {}: {}",
                    profile.name,
                    terminal.name,
                    spec.display_command()
                );
            }
            Err(err) => {
                self.status_message = format!("Failed to launch {}: {err}", terminal.name);
            }
        }
    }

    pub fn open_quick_uri(&mut self) {
        let raw = self.quick_uri.trim().to_string();
        if raw.is_empty() {
            self.status_message =
                "Enter a quick URI (e.g. ssh://user@host?terminal=ghostty, sftp://..., smb://host/share, s3://bucket, local://)"
                    .to_string();
            return;
        }
        match parse_quick_uri(&raw) {
            Ok(profile) => {
                self.quick_uri.clear();
                self.open_profile(profile);
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn open_local_files_tab(&mut self, fs: LocalFs) {
        let id = self.alloc_tab_id();
        let root = fs.root_path();
        self.tabs.push(WorkspaceTab::open_local_files(id, fs));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        self.status_message = format!("Browsing local directory {root}");
    }

    pub fn open_terminals_manager_tab(&mut self) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::TerminalsManager))
        {
            self.active_tab = Some(idx);
            self.reconcile_focus_for_active_tab();
            self.refresh_detected_terminals();
            return;
        }
        self.refresh_detected_terminals();
        let id = self.alloc_tab_id();
        self.tabs.push(WorkspaceTab::open_terminals_manager(id));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        self.status_message =
            "Managing custom external terminals (Ghostty, WezTerm, Alacritty, Custom)".to_string();
    }

    pub fn open_plugins_manager_tab(&mut self) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::PluginsManager))
        {
            self.active_tab = Some(idx);
            self.reconcile_focus_for_active_tab();
            self.rescan_plugins();
            return;
        }
        self.rescan_plugins();
        let id = self.alloc_tab_id();
        self.tabs.push(WorkspaceTab::open_plugins_manager(id));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        self.status_message = "Managing on-demand protocol plugins (SFTP, SMB, S3)".to_string();
    }

    pub fn rescan_plugins(&mut self) {
        if let Ok(mut mgr) = self.plugin_manager.lock() {
            if let Err(err) = mgr.scan() {
                self.status_message = format!("Plugin scan error: {err}");
            } else {
                self.status_message = format!(
                    "Scanned plugins ({} installed)",
                    mgr.installed_plugins().len()
                );
            }
        }
    }

    pub fn refresh_plugin_catalog_from_url(&mut self, url: impl Into<String>) -> bool {
        let url = url.into();
        let trimmed = url.trim();
        if trimmed.is_empty() {
            self.status_message =
                "Enter a plugin catalog URL (https://.../catalog.toml or file:///.../catalog.json)"
                    .to_string();
            return false;
        }
        let result = match self.plugin_manager.lock() {
            Ok(mut mgr) => mgr.refresh_catalog_from_url(trimmed, self.downloader.as_ref()),
            Err(_) => {
                self.status_message = "Plugin manager lock poisoned".to_string();
                return false;
            }
        };
        match result {
            Ok(count) => {
                self.plugin_catalog_url_input.clear();
                self.status_message =
                    format!("Loaded plugin catalog ({count} entries) from {trimmed}");
                true
            }
            Err(err) => {
                self.status_message = format!("Catalog load failed: {err}");
                false
            }
        }
    }

    pub fn install_catalog_plugin(&mut self, plugin_id: &str) -> bool {
        let target = current_target_triple();
        let result = {
            match self.plugin_manager.lock() {
                Ok(mut mgr) => {
                    mgr.install_from_catalog(plugin_id, &target, self.downloader.as_ref())
                }
                Err(_) => {
                    self.status_message = "Plugin manager lock poisoned".to_string();
                    return false;
                }
            }
        };
        match result {
            Ok(installed) => {
                self.status_message = format!(
                    "Installed & enabled plugin '{}' v{} (SHA-256 verified)",
                    installed.manifest.id, installed.manifest.version
                );
                true
            }
            Err(err) => {
                self.status_message = format!("Plugin install failed: {err}");
                false
            }
        }
    }

    /// Retries connecting an active `RemoteProfile` tab (SFTP/SMB/S3) and upgrades it IN PLACE
    /// to a live `FileBrowser` tab on success instead of spawning a duplicate tab.
    pub fn retry_active_remote_profile(&mut self) -> bool {
        let Some(idx) = self.active_tab else {
            return false;
        };
        let Some((tab_id, profile)) = self.tabs.get(idx).and_then(|tab| match &tab.kind {
            TabKind::RemoteProfile { profile, .. } => Some((tab.id, profile.clone())),
            _ => None,
        }) else {
            return false;
        };

        if !profile.kind().supports_filesystem() {
            self.open_profile(profile);
            return true;
        }

        match self.registry.open_remote_fs(&profile) {
            Ok(remote_fs) => {
                let badge = format!("{} PLUGIN", profile.kind().short_label());
                let title = profile.name.clone();
                let endpoint = profile.endpoint_summary();
                self.tabs[idx] = WorkspaceTab::open_file_browser(tab_id, title, badge, remote_fs);
                self.reconcile_focus_for_active_tab();
                self.status_message = format!("Connected to {endpoint} via plugin");
                true
            }
            Err(ProtocolError::PluginRequired { plugin_id, .. }) => {
                if let TabKind::RemoteProfile {
                    plugin_required_id,
                    last_error,
                    ..
                } = &mut self.tabs[idx].kind
                {
                    *plugin_required_id = Some(plugin_id.clone());
                    *last_error = None;
                }
                self.status_message = format!(
                    "Plugin '{plugin_id}' is still required — install and enable it in Plugins"
                );
                false
            }
            Err(err) => {
                if let TabKind::RemoteProfile {
                    plugin_required_id,
                    last_error,
                    ..
                } = &mut self.tabs[idx].kind
                {
                    *plugin_required_id = None;
                    *last_error = Some(err.to_string());
                }
                self.status_message = format!("Plugin connection failed: {err}");
                false
            }
        }
    }

    pub fn install_local_plugin_dir(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        let result = match self.plugin_manager.lock() {
            Ok(mut mgr) => mgr.install_from_local_dir(&dir),
            Err(_) => {
                self.status_message = "Plugin manager lock poisoned".to_string();
                return;
            }
        };
        match result {
            Ok(installed) => {
                self.plugin_local_dir_input.clear();
                self.status_message = format!(
                    "Installed local plugin '{}' v{} (SHA-256 verified)",
                    installed.manifest.id, installed.manifest.version
                );
            }
            Err(err) => {
                self.status_message = format!("Local plugin install failed: {err}");
            }
        }
    }

    pub fn set_plugin_enabled(&mut self, plugin_id: &str, enabled: bool) {
        if let Ok(mut mgr) = self.plugin_manager.lock() {
            match mgr.set_enabled(plugin_id, enabled) {
                Ok(()) => {
                    let verb = if enabled { "Enabled" } else { "Disabled" };
                    self.status_message = format!("{verb} plugin '{plugin_id}'");
                }
                Err(err) => {
                    self.status_message = format!("Failed to update plugin '{plugin_id}': {err}");
                }
            }
        }
    }

    pub fn uninstall_plugin(&mut self, plugin_id: &str) {
        if let Ok(mut mgr) = self.plugin_manager.lock() {
            match mgr.uninstall(plugin_id) {
                Ok(()) => {
                    self.status_message = format!("Uninstalled plugin '{plugin_id}'");
                }
                Err(err) => {
                    self.status_message = format!("Failed to uninstall '{plugin_id}': {err}");
                }
            }
        }
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        self.active_tab = if self.tabs.is_empty() {
            None
        } else {
            Some(idx.min(self.tabs.len() - 1))
        };
        self.reconcile_focus_for_active_tab();
        self.status_message = format!("Closed '{}'", removed.title);
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.active_tab = Some(idx);
            self.reconcile_focus_for_active_tab();
        }
    }

    fn reconcile_focus_for_active_tab(&mut self) {
        if self.show_new_profile_modal {
            return;
        }
        match self.active_tab().map(|t| &t.kind) {
            Some(TabKind::LocalTerminal { .. }) => {
                self.focused_target = FocusedTarget::TerminalViewport;
            }
            _ => {
                if matches!(
                    self.focused_target,
                    FocusedTarget::TerminalViewport | FocusedTarget::TerminalCommand
                ) {
                    self.focused_target = FocusedTarget::None;
                }
            }
        }
    }

    pub fn run_active_probe(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.run_probe();
            if let TabKind::RemoteProfile {
                probe_report: Some(report),
                ..
            } = &tab.kind
            {
                self.status_message = report.detail.clone();
            } else if let TabKind::RemoteProfile {
                last_error: Some(err),
                ..
            } = &tab.kind
            {
                self.status_message = err.clone();
            }
        }
    }

    pub fn send_active_terminal_command(&mut self, cmd: Option<String>) {
        if let Some(tab) = self.active_tab_mut() {
            if let Some(text) = cmd
                && let TabKind::LocalTerminal { command_input, .. } = &mut tab.kind
            {
                *command_input = text;
            }
            if let Err(err) = tab.send_terminal_command() {
                self.status_message = format!("Write failed: {err}");
            }
        }
    }

    fn persist_store(&mut self) {
        if let Err(err) = self.store.save() {
            self.status_message = format!("Saved in memory, disk write failed: {err}");
        }
    }

    fn persist_settings(&mut self) {
        if let Err(err) = self.settings.save() {
            self.status_message = format!("Updated in memory, settings write failed: {err}");
        }
    }

    fn preferred_external_terminal_id(&self) -> Option<String> {
        if let Some(id) = self.settings.settings().default_terminal.external_id() {
            return Some(id.to_string());
        }
        if let Some(found) = self.detected_terminals.iter().find(|t| t.available) {
            return Some(found.profile.id.clone());
        }
        self.detected_terminals
            .first()
            .map(|t| t.profile.id.clone())
    }

    fn external_terminal_id_for_profile(&self, profile: &ConnectionProfile) -> Option<String> {
        if let Some(id) = profile.terminal_target().and_then(|t| t.external_id()) {
            return Some(id.to_string());
        }
        self.preferred_external_terminal_id()
    }

    fn cycle_form_focus(&mut self, reverse: bool) -> bool {
        let modal_fields: &[FocusedTarget] = if self.show_new_profile_modal {
            match self.draft.protocol {
                ProtocolKind::LocalTerminal => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileLocalShell,
                    FocusedTarget::ProfileLocalCwd,
                ],
                ProtocolKind::Ssh => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfileKeyPath,
                    FocusedTarget::ProfileJumpHost,
                ],
                ProtocolKind::Sftp => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfileRemotePath,
                    FocusedTarget::ProfileKeyPath,
                ],
                ProtocolKind::Smb => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfileSmbShare,
                    FocusedTarget::ProfileSmbDomain,
                    FocusedTarget::ProfileRemotePath,
                ],
                ProtocolKind::S3 => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileS3Bucket,
                    FocusedTarget::ProfileS3Region,
                    FocusedTarget::ProfileS3Endpoint,
                    FocusedTarget::ProfileS3Prefix,
                ],
            }
        } else if matches!(
            self.focused_target,
            FocusedTarget::CustomTermName
                | FocusedTarget::CustomTermId
                | FocusedTarget::CustomTermProgram
                | FocusedTarget::CustomTermBaseArgs
                | FocusedTarget::CustomTermCwdArgs
                | FocusedTarget::CustomTermExecArgs
        ) {
            &[
                FocusedTarget::CustomTermName,
                FocusedTarget::CustomTermId,
                FocusedTarget::CustomTermProgram,
                FocusedTarget::CustomTermBaseArgs,
                FocusedTarget::CustomTermCwdArgs,
                FocusedTarget::CustomTermExecArgs,
            ]
        } else {
            return false;
        };

        let len = modal_fields.len();
        let next_idx = match modal_fields.iter().position(|t| *t == self.focused_target) {
            Some(pos) => {
                if reverse {
                    (pos + len - 1) % len
                } else {
                    (pos + 1) % len
                }
            }
            None => 0,
        };
        self.focused_target = modal_fields[next_idx];
        true
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if key == "escape" {
            if self.show_new_profile_modal {
                self.close_new_profile_modal();
                cx.notify();
                return;
            }
            if self.focused_target == FocusedTarget::TerminalViewport
                && let Some(tab) = self.active_tab()
                && matches!(tab.kind, TabKind::LocalTerminal { .. })
            {
                let _ = tab.write_terminal_bytes(&[0x1b]);
                return;
            }
            self.focused_target = FocusedTarget::None;
            cx.notify();
            return;
        }

        // Direct interactive keyboard forwarding into the live embedded PTY viewport.
        if self.focused_target == FocusedTarget::TerminalViewport
            && !self.show_new_profile_modal
            && matches!(
                self.active_tab().map(|t| &t.kind),
                Some(TabKind::LocalTerminal { .. })
            )
        {
            let is_paste =
                (mods.platform || (mods.control && mods.shift)) && key.eq_ignore_ascii_case("v");
            if is_paste {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                    && let Some(tab) = self.active_tab()
                {
                    let _ = tab.write_terminal_bytes(text.as_bytes());
                    cx.notify();
                }
                return;
            }
            if let Some(bytes) = key_event_to_pty_bytes(event)
                && let Some(tab) = self.active_tab()
            {
                let _ = tab.write_terminal_bytes(&bytes);
                cx.notify();
            }
            return;
        }

        if key == "tab"
            && !mods.control
            && !mods.platform
            && !mods.alt
            && self.cycle_form_focus(mods.shift)
        {
            cx.notify();
            return;
        }

        if self.focused_target == FocusedTarget::None {
            return;
        }

        // Enter submits active input field where appropriate.
        if key == "enter" {
            match self.focused_target {
                FocusedTarget::QuickUri => self.open_quick_uri(),
                FocusedTarget::TerminalCommand => self.send_active_terminal_command(None),
                FocusedTarget::PluginCatalogUrl => {
                    let url = self.plugin_catalog_url_input.trim().to_string();
                    if !url.is_empty() {
                        self.refresh_plugin_catalog_from_url(url);
                    }
                }
                FocusedTarget::PluginLocalDir => {
                    let path = self.plugin_local_dir_input.trim().to_string();
                    if !path.is_empty() {
                        self.install_local_plugin_dir(path);
                    }
                }
                FocusedTarget::ProfileName
                | FocusedTarget::ProfileGroup
                | FocusedTarget::ProfileHost
                | FocusedTarget::ProfilePort
                | FocusedTarget::ProfileUsername
                | FocusedTarget::ProfileKeyPath
                | FocusedTarget::ProfileJumpHost
                | FocusedTarget::ProfileRemotePath
                | FocusedTarget::ProfileSmbShare
                | FocusedTarget::ProfileSmbDomain
                | FocusedTarget::ProfileS3Bucket
                | FocusedTarget::ProfileS3Region
                | FocusedTarget::ProfileS3Endpoint
                | FocusedTarget::ProfileS3Prefix
                | FocusedTarget::ProfileLocalShell
                | FocusedTarget::ProfileLocalCwd => {
                    self.save_new_profile();
                }
                FocusedTarget::CustomTermId
                | FocusedTarget::CustomTermName
                | FocusedTarget::CustomTermProgram
                | FocusedTarget::CustomTermBaseArgs
                | FocusedTarget::CustomTermCwdArgs
                | FocusedTarget::CustomTermExecArgs => {
                    self.save_custom_terminal_draft();
                }
                _ => {}
            }
            cx.notify();
            return;
        }

        let clipboard_text = if (mods.platform || mods.control) && key.eq_ignore_ascii_case("v") {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            None
        };

        let Some(buf) = self.focused_string_mut() else {
            return;
        };

        if let Some(pasted) = clipboard_text {
            let single_line = pasted.replace(['\r', '\n'], "");
            buf.push_str(&single_line);
            cx.notify();
            return;
        }

        if key == "backspace" {
            if mods.platform || mods.control {
                buf.clear();
            } else {
                buf.pop();
            }
            cx.notify();
            return;
        }

        if mods.control && key.eq_ignore_ascii_case("u") {
            buf.clear();
            cx.notify();
            return;
        }

        // Accept printable `key_char` even when `mods.alt` is held so macOS Option-composed
        // characters (e.g. `@`, `[`, `]`, `~` on European layouts) work in all input fields.
        if !mods.control && !mods.platform {
            if let Some(ch) = &event.keystroke.key_char {
                let mut pushed = false;
                for c in ch.chars() {
                    if !c.is_control() {
                        buf.push(c);
                        pushed = true;
                    }
                }
                if pushed {
                    cx.notify();
                }
            } else if !mods.alt && key == "space" {
                buf.push(' ');
                cx.notify();
            } else if !mods.alt
                && key.len() == 1
                && let Some(ch) = key.chars().next()
                && !ch.is_control()
            {
                let out = if mods.shift {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                };
                buf.push(out);
                cx.notify();
            }
        }
    }

    fn focused_string_mut(&mut self) -> Option<&mut String> {
        match self.focused_target {
            FocusedTarget::QuickUri => Some(&mut self.quick_uri),
            FocusedTarget::SidebarSearch => Some(&mut self.search_query),
            FocusedTarget::TerminalCommand => {
                if let Some(TabKind::LocalTerminal { command_input, .. }) =
                    self.active_tab_mut().map(|t| &mut t.kind)
                {
                    Some(command_input)
                } else {
                    None
                }
            }
            FocusedTarget::ProfileName => Some(&mut self.draft.name),
            FocusedTarget::ProfileGroup => Some(&mut self.draft.group),
            FocusedTarget::ProfileHost => Some(&mut self.draft.host),
            FocusedTarget::ProfilePort => Some(&mut self.draft.port),
            FocusedTarget::ProfileUsername => Some(&mut self.draft.username),
            FocusedTarget::ProfileKeyPath => Some(&mut self.draft.key_path),
            FocusedTarget::ProfileJumpHost => Some(&mut self.draft.jump_host),
            FocusedTarget::ProfileRemotePath => Some(&mut self.draft.remote_path),
            FocusedTarget::ProfileSmbShare => Some(&mut self.draft.smb_share),
            FocusedTarget::ProfileSmbDomain => Some(&mut self.draft.smb_domain),
            FocusedTarget::ProfileS3Bucket => Some(&mut self.draft.s3_bucket),
            FocusedTarget::ProfileS3Region => Some(&mut self.draft.s3_region),
            FocusedTarget::ProfileS3Endpoint => Some(&mut self.draft.s3_endpoint),
            FocusedTarget::ProfileS3Prefix => Some(&mut self.draft.s3_prefix),
            FocusedTarget::ProfileLocalShell => Some(&mut self.draft.local_shell),
            FocusedTarget::ProfileLocalCwd => Some(&mut self.draft.local_working_dir),
            FocusedTarget::CustomTermId => Some(&mut self.custom_term_draft.id),
            FocusedTarget::CustomTermName => Some(&mut self.custom_term_draft.name),
            FocusedTarget::CustomTermProgram => Some(&mut self.custom_term_draft.program),
            FocusedTarget::CustomTermBaseArgs => Some(&mut self.custom_term_draft.base_args),
            FocusedTarget::CustomTermCwdArgs => Some(&mut self.custom_term_draft.working_dir_args),
            FocusedTarget::CustomTermExecArgs => Some(&mut self.custom_term_draft.exec_args),
            FocusedTarget::PluginCatalogUrl => Some(&mut self.plugin_catalog_url_input),
            FocusedTarget::PluginLocalDir => Some(&mut self.plugin_local_dir_input),
            FocusedTarget::None | FocusedTarget::TerminalViewport => None,
        }
    }

    /// Renders a single-line text input sized for a horizontal `flex_row()` container.
    fn render_row_input_box(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_input_box_inner(id, target, value, placeholder, true, palette, cx)
    }

    /// Renders a single-line text input sized for a vertical `flex_col()` container (`w_full()`,
    /// without `.flex_1()` so it never stretches vertically or collapses to zero height).
    fn render_col_input_box(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_input_box_inner(id, target, value, placeholder, false, palette, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_input_box_inner(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        in_row: bool,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_focused = self.focused_target == target;
        let display = if value.is_empty() {
            if is_focused {
                "|".to_string()
            } else {
                placeholder.to_string()
            }
        } else if is_focused {
            format!("{value}|")
        } else {
            value.to_string()
        };
        let text_color = if value.is_empty() && !is_focused {
            palette.text_muted
        } else {
            palette.text_primary
        };

        let base = div().id(id).debug_selector(move || id.to_string());
        let sized = if in_row {
            base.flex_1().min_w(px(80.0))
        } else {
            base.w_full().flex_shrink_0()
        };

        sized
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(palette.bg_input)
            .border_1()
            .border_color(if is_focused {
                palette.border_focus
            } else {
                palette.border
            })
            .overflow_x_hidden()
            .whitespace_nowrap()
            .text_sm()
            .text_color(text_color)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focused_target = target;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            )
            .child(display)
            .into_any_element()
    }

    fn render_top_bar(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let active_term_label = match &self.settings.settings().default_terminal {
            TerminalTarget::Embedded => "Term: Embedded".to_string(),
            TerminalTarget::External { terminal_id } => {
                let name = self
                    .settings
                    .settings()
                    .find_terminal(terminal_id)
                    .map(|t| t.name)
                    .unwrap_or_else(|| terminal_id.clone());
                format!("Term: {name}")
            }
        };
        let theme_label = if self.is_dark_mode() { "Light" } else { "Dark" };

        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .bg(palette.bg_surface)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child("rtermx"),
            )
            .child(badge("GPUI", palette.accent_soft, palette.accent))
            .child(self.render_row_input_box(
                "quick-uri-input",
                FocusedTarget::QuickUri,
                &self.quick_uri,
                "Quick URI: ssh://user@host?terminal=ghostty | sftp:// | smb:// | s3:// | local://",
                palette,
                cx,
            ))
            .child(action_button(
                "btn-connect",
                "Connect",
                true,
                palette,
                cx.listener(|this, _, window, cx| {
                    this.open_quick_uri();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-local-shell",
                "Local Shell",
                false,
                palette,
                cx.listener(|this, _, window, cx| {
                    let title = format!("Local Shell #{}", this.next_tab_id);
                    let profile = ConnectionProfile::new(
                        "quick-local",
                        title,
                        ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
                    );
                    this.open_profile(profile);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-local-files",
                "Local Files",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_local_files_tab(LocalFs::user_home());
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-terminals",
                active_term_label,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_terminals_manager_tab();
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-plugins",
                "Plugins",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_plugins_manager_tab();
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-new-profile",
                "+ Profile",
                false,
                palette,
                cx.listener(|this, _, window, cx| {
                    this.open_new_profile_modal(None);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            ))
            .child(action_button(
                "btn-theme",
                theme_label,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.toggle_theme();
                    cx.notify();
                }),
            ))
            .into_any_element()
    }

    fn render_sidebar(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let filters = [
            (ProtocolFilter::All, "All"),
            (ProtocolFilter::Only(ProtocolKind::LocalTerminal), "Local"),
            (ProtocolFilter::Only(ProtocolKind::Ssh), "SSH"),
            (ProtocolFilter::Only(ProtocolKind::Sftp), "SFTP"),
            (ProtocolFilter::Only(ProtocolKind::Smb), "SMB"),
            (ProtocolFilter::Only(ProtocolKind::S3), "S3"),
        ];

        let visible: Vec<ConnectionProfile> = self
            .store
            .filter(self.filter.as_option(), &self.search_query)
            .into_iter()
            .cloned()
            .collect();

        let ext_term_id = self.preferred_external_terminal_id();
        let ext_term_name = ext_term_id
            .as_deref()
            .and_then(|id| self.settings.settings().find_terminal(id))
            .map(|t| t.name)
            .unwrap_or_else(|| "External".to_string());

        let mut filter_row = div().flex().flex_row().flex_wrap().gap(px(4.0));
        for (filter_val, label) in filters {
            let active = self.filter == filter_val;
            filter_row = filter_row.child(action_button(
                SharedString::from(format!("filter-{label}")),
                label,
                active,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.filter = filter_val;
                    cx.notify();
                }),
            ));
        }

        let mut list = div()
            .id("sidebar-profile-list")
            .debug_selector(|| "sidebar-profile-list".to_string())
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .overflow_y_scroll();

        if visible.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("No matching profiles."),
            );
        } else {
            for profile in visible {
                let (badge_bg, badge_fg) = palette.protocol_badge(profile.kind());
                let open_profile = profile.clone();
                let ext_profile = profile.clone();
                let profile_ext_id = self.external_terminal_id_for_profile(&profile);
                let profile_ext_name = profile_ext_id
                    .as_deref()
                    .and_then(|id| self.settings.settings().find_terminal(id))
                    .map(|t| t.name)
                    .unwrap_or_else(|| ext_term_name.clone());
                let delete_id = profile.id.clone();
                let supports_external = matches!(
                    profile.kind(),
                    ProtocolKind::LocalTerminal | ProtocolKind::Ssh
                );

                let mut actions =
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(action_button(
                            SharedString::from(format!("open-{}", profile.id)),
                            "Open",
                            false,
                            palette,
                            cx.listener(move |this, _, window, cx| {
                                this.open_profile(open_profile.clone());
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        ));

                if supports_external && let Some(term_id) = profile_ext_id {
                    actions = actions.child(action_button(
                        SharedString::from(format!("ext-{}", profile.id)),
                        profile_ext_name,
                        false,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.launch_in_external_terminal(&ext_profile, &term_id);
                            cx.notify();
                        }),
                    ));
                }

                actions = actions.child(div().flex_1()).child(
                    div()
                        .id(SharedString::from(format!("del-{}", profile.id)))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(palette.danger_soft)
                        .text_xs()
                        .text_color(palette.danger)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_profile(&delete_id);
                            cx.notify();
                        }))
                        .child("Delete"),
                );

                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(palette.bg_surface_alt)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(badge(profile.kind().short_label(), badge_bg, badge_fg))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_x_hidden()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(profile.name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .min_w(px(0.0))
                                .overflow_x_hidden()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(profile.endpoint_summary()),
                        )
                        .child(actions),
                );
            }
        }

        div()
            .w(px(290.0))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .bg(palette.bg_surface)
            .border_r_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("Connections"),
                    )
                    .child(badge(
                        format!("{}", self.store.len()),
                        palette.neutral_soft,
                        palette.text_secondary,
                    )),
            )
            .child(self.render_col_input_box(
                "sidebar-search-input",
                FocusedTarget::SidebarSearch,
                &self.search_query,
                "Filter profiles...",
                palette,
                cx,
            ))
            .child(filter_row)
            .child(div().h(px(1.0)).bg(palette.border))
            .child(list)
            .into_any_element()
    }

    fn render_tab_strip(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let mut strip = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(6.0))
            .bg(palette.bg_surface_alt)
            .border_b_1()
            .border_color(palette.border);

        if self.tabs.is_empty() {
            strip = strip.child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("No active sessions — open a profile, launch Ghostty / Local Shell, or manage Plugins"),
            );
        } else {
            for (idx, tab) in self.tabs.iter().enumerate() {
                let is_active = self.active_tab == Some(idx);
                strip = strip.child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(230.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_active {
                            palette.accent
                        } else {
                            palette.bg_elevated
                        })
                        .text_xs()
                        .text_color(if is_active {
                            palette.text_on_accent
                        } else {
                            palette.text_primary
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("tab-select-{}", tab.id)))
                                .min_w(px(0.0))
                                .max_w(px(195.0))
                                .overflow_x_hidden()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_tab(idx);
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .child(tab.title.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("tab-close-{}", tab.id)))
                                .flex_shrink_0()
                                .px(px(4.0))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.close_tab(idx);
                                    cx.notify();
                                }))
                                .child("x"),
                        ),
                );
            }
        }

        strip.into_any_element()
    }

    fn render_welcome(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let ext_id = self.preferred_external_terminal_id();
        let ext_name = ext_id
            .as_deref()
            .and_then(|id| self.settings.settings().find_terminal(id))
            .map(|t| t.name);

        let mut quick_actions =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_button(
                    "welcome-launch-embedded",
                    "Launch Embedded Terminal",
                    true,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        let title = format!("Local Shell #{}", this.next_tab_id);
                        this.open_embedded_local_terminal(title, LocalTerminalConfig::default());
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                ));

        if let (Some(term_id), Some(term_name)) = (ext_id, ext_name) {
            quick_actions = quick_actions.child(action_button(
                "welcome-launch-external",
                format!("Launch in {term_name}"),
                false,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let profile = ConnectionProfile::new(
                        "welcome-ext",
                        "Local Shell",
                        ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
                    );
                    this.launch_in_external_terminal(&profile, &term_id);
                    cx.notify();
                }),
            ));
        }

        quick_actions = quick_actions
            .child(action_button(
                "welcome-local-files",
                "Open Local File Browser",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_local_files_tab(LocalFs::user_home());
                    cx.notify();
                }),
            ))
            .child(action_button(
                "welcome-terminals",
                "Custom Terminals (Ghostty...)",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_terminals_manager_tab();
                    cx.notify();
                }),
            ))
            .child(action_button(
                "welcome-plugins",
                "On-Demand Plugins (SFTP/SMB/S3)",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.open_plugins_manager_tab();
                    cx.notify();
                }),
            ));

        // Detected local terminals preview
        let mut detected_row = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for item in &self.detected_terminals {
            let (bg, fg) = if item.available {
                (palette.success_soft, palette.success)
            } else {
                (palette.neutral_soft, palette.text_muted)
            };
            let label = if item.available {
                format!("{} (Detected)", item.profile.name)
            } else {
                item.profile.name.clone()
            };
            detected_row = detected_row.child(badge(label, bg, fg));
        }

        // Protocol capability & plugin matrix
        let mut matrix = div().flex().flex_col().gap(px(8.0));
        let mgr_guard = self.plugin_manager.lock().ok();
        for &kind in ProtocolKind::ALL {
            let desc = match mgr_guard.as_deref() {
                Some(mgr) => describe_protocol_with_plugins(kind, mgr),
                None => rtermx_protocols::describe_protocol(kind),
            };
            let (p_bg, p_fg) = palette.protocol_badge(kind);
            let (status_text, detail_text, s_bg, s_fg) = match desc.status {
                BackendStatus::BuiltInReady => (
                    "Core Ready".to_string(),
                    "Built-in GPUI PTY terminal + Ghostty/custom external terminal handoff + LocalFs."
                        .to_string(),
                    palette.success_soft,
                    palette.success,
                ),
                BackendStatus::CorePlanned {
                    planned_crate,
                    summary,
                } => (
                    "External Ready".to_string(),
                    format!("{summary} (planned embedded crate: {planned_crate})"),
                    palette.accent_soft,
                    palette.accent,
                ),
                BackendStatus::PluginManaged {
                    plugin_id,
                    planned_crate,
                    summary,
                    installed_and_ready,
                } => {
                    if installed_and_ready {
                        (
                            "Plugin Active".to_string(),
                            format!("{summary} (loaded from plugin '{plugin_id}')"),
                            palette.success_soft,
                            palette.success,
                        )
                    } else {
                        (
                            "Plugin On-Demand".to_string(),
                            format!(
                                "{summary} — install '{plugin_id}' ({planned_crate}) on demand in Plugins"
                            ),
                            palette.warning_soft,
                            palette.warning,
                        )
                    }
                }
            };

            matrix = matrix.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(badge(kind.short_label(), p_bg, p_fg))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(kind.display_name()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(detail_text),
                            ),
                    )
                    .child(badge(status_text, s_bg, s_fg)),
            );
        }

        div()
            .id("welcome-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child("Welcome to rtermx"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette.text_secondary)
                    .child(
                        "GPU-accelerated GPUI desktop client with custom terminal handoff (Ghostty, WezTerm, Alacritty, Kitty, Custom) and a lightweight plugin architecture for SFTP, SMB, and S3.",
                    ),
            )
            .child(quick_actions)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("Local Custom Terminals"),
                    )
                    .child(detected_row),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child("Protocol Core & On-Demand Plugin Matrix"),
            )
            .child(matrix)
            .into_any_element()
    }

    fn render_terminal_tab(
        &self,
        tab: &WorkspaceTab,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TabKind::LocalTerminal {
            config,
            session,
            command_input,
        } = &tab.kind
        else {
            return div().into_any_element();
        };

        let snap = session.snapshot();
        let visible_end = snap
            .lines
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .map(|idx| idx + 1)
            .unwrap_or(1)
            .max((snap.cursor_row as usize) + 1)
            .min(snap.lines.len());

        let is_term_focused = self.focused_target == FocusedTarget::TerminalViewport;
        let ext_id = self.preferred_external_terminal_id();
        let handoff_cfg = config.clone();
        let handoff_title = tab.title.clone();

        let header_info = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(badge("LOCAL PTY", palette.success_soft, palette.success))
            .child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(format!(
                        "Shell: {} ({}x{})",
                        session.shell(),
                        snap.cols,
                        snap.rows
                    )),
            )
            .child(if snap.alive {
                badge("Running", palette.success_soft, palette.success)
            } else {
                let msg = snap.exit_status.as_deref().unwrap_or("Exited");
                badge(
                    format!("Exited ({msg})"),
                    palette.danger_soft,
                    palette.danger,
                )
            });

        let mut header_actions = div()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));

        if let Some(term_id) = ext_id {
            let label = self
                .settings
                .settings()
                .find_terminal(&term_id)
                .map(|t| format!("Open in {}", t.name))
                .unwrap_or_else(|| "Open External".to_string());
            header_actions = header_actions.child(action_button(
                "term-handoff-ext",
                label,
                false,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let profile = ConnectionProfile::new(
                        "handoff-local",
                        handoff_title.clone(),
                        ConnectionConfig::LocalTerminal(handoff_cfg.clone()),
                    );
                    this.launch_in_external_terminal(&profile, &term_id);
                    cx.notify();
                }),
            ));
        }

        header_actions = header_actions
            .child(action_button(
                "term-ctrl-c",
                "Ctrl+C",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    if let Some(tab) = this.active_tab()
                        && let Err(err) = tab.send_interrupt()
                    {
                        this.status_message = format!("Ctrl+C failed: {err}");
                    }
                    cx.notify();
                }),
            ))
            .child(action_button(
                "term-clear",
                "Clear",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    if let Some(tab) = this.active_tab() {
                        tab.clear_terminal();
                        this.status_message = "Cleared terminal screen".to_string();
                    }
                    cx.notify();
                }),
            ))
            .child(action_button(
                "term-restart",
                "Restart",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    let wake = this.make_wake();
                    if let Some(tab) = this.active_tab_mut() {
                        match tab.restart_terminal(Some(wake)) {
                            Ok(()) => this.status_message = "Restarted local terminal".to_string(),
                            Err(err) => this.status_message = format!("Restart failed: {err}"),
                        }
                    }
                    cx.notify();
                }),
            ));

        let header = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(header_info)
            .child(header_actions);

        let mut viewport = div()
            .id("terminal-viewport")
            .debug_selector(|| "terminal-viewport".to_string())
            .flex_1()
            .min_h(px(0.0))
            .overflow_x_hidden()
            .overflow_y_scroll()
            .p(px(12.0))
            .rounded(px(6.0))
            .bg(palette.bg_terminal)
            .border_1()
            .border_color(if is_term_focused {
                palette.border_focus
            } else {
                palette.border
            })
            .flex()
            .flex_col()
            .gap(px(2.0))
            .font_family(self.resolved_terminal_font.clone())
            .text_size(px(self.settings.settings().embedded_font_size))
            .text_color(palette.text_terminal)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focused_target = FocusedTarget::TerminalViewport;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            );

        for (row_idx, line) in snap.lines[..visible_end].iter().enumerate() {
            if is_term_focused && snap.alive && row_idx == snap.cursor_row as usize {
                let (before, cursor_ch, after) =
                    split_line_at_display_col(line, snap.cursor_col as usize);
                let mut row_div = div().flex().flex_row().whitespace_nowrap();
                if !before.is_empty() {
                    row_div = row_div.child(before);
                }
                row_div = row_div.child(
                    div()
                        .bg(palette.accent)
                        .text_color(palette.text_on_accent)
                        .child(cursor_ch),
                );
                if !after.is_empty() {
                    row_div = row_div.child(after);
                }
                viewport = viewport.child(row_div);
            } else {
                let text = if line.is_empty() {
                    " ".to_string()
                } else {
                    line.clone()
                };
                viewport = viewport.child(div().whitespace_nowrap().child(text));
            }
        }

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .p(px(10.0))
            .gap(px(8.0))
            .child(header)
            .child(viewport)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(palette.accent)
                            .child("$"),
                    )
                    .child(self.render_row_input_box(
                        "term-command-input",
                        FocusedTarget::TerminalCommand,
                        command_input,
                        "Click terminal above to type directly, or enter a command here and press Enter...",
                        palette,
                        cx,
                    ))
                    .child(action_button(
                        "term-send",
                        "Send",
                        true,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.send_active_terminal_command(None);
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_file_browser_tab(
        &self,
        tab: &WorkspaceTab,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TabKind::FileBrowser {
            badge_label,
            current_path,
            entries,
            selected_preview,
            last_error,
            ..
        } = &tab.kind
        else {
            return div().into_any_element();
        };

        let up_path = tab.parent_path();
        let refresh_path = current_path.clone();

        let mut list = div()
            .id("file-browser-list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(8.0))
            .rounded(px(6.0))
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap(px(4.0));

        if entries.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("(empty directory)"),
            );
        } else {
            for (i, entry) in entries.iter().enumerate() {
                let entry_clone = entry.clone();
                let is_dir = entry.kind.is_container();
                let label = if is_dir {
                    format!("{}/", entry.name)
                } else {
                    entry.name.clone()
                };
                let (b_bg, b_fg) = if is_dir {
                    (palette.accent_soft, palette.accent)
                } else {
                    (palette.neutral_soft, palette.text_muted)
                };

                list = list.child(
                    div()
                        .id(SharedString::from(format!("fs-entry-{i}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(tab) = this.active_tab_mut() {
                                if entry_clone.kind.is_container() {
                                    let p = entry_clone.path.clone();
                                    match tab.navigate_dir(p.clone()) {
                                        Ok(()) => this.status_message = format!("Listed {p}"),
                                        Err(err) => {
                                            this.status_message = format!("List failed: {err}")
                                        }
                                    }
                                } else {
                                    match tab.preview_file(&entry_clone) {
                                        Ok(()) => {
                                            this.status_message =
                                                format!("Previewing {}", entry_clone.name)
                                        }
                                        Err(err) => {
                                            this.status_message = format!("Preview failed: {err}")
                                        }
                                    }
                                }
                            }
                            cx.notify();
                        }))
                        .child(badge(entry.kind.label(), b_bg, b_fg))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_x_hidden()
                                .text_sm()
                                .text_color(palette.text_primary)
                                .child(label),
                        )
                        .child(if is_dir {
                            div().into_any_element()
                        } else {
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(format_bytes(entry.size))
                                .into_any_element()
                        }),
                );
            }
        }

        let mut container = div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .p(px(12.0))
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(badge(
                        badge_label.clone(),
                        palette.accent_soft,
                        palette.accent,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_x_hidden()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(current_path.clone()),
                    )
                    .child(action_button(
                        "fs-up",
                        "Up",
                        false,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(parent) = &up_path
                                && let Some(tab) = this.active_tab_mut()
                            {
                                match tab.navigate_dir(parent.clone()) {
                                    Ok(()) => this.status_message = format!("Listed {parent}"),
                                    Err(err) => this.status_message = format!("List failed: {err}"),
                                }
                            }
                            cx.notify();
                        }),
                    ))
                    .child(action_button(
                        "fs-refresh",
                        "Refresh",
                        false,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(tab) = this.active_tab_mut() {
                                match tab.navigate_dir(refresh_path.clone()) {
                                    Ok(()) => {
                                        this.status_message = format!("Refreshed {refresh_path}")
                                    }
                                    Err(err) => {
                                        this.status_message = format!("Refresh failed: {err}")
                                    }
                                }
                            }
                            cx.notify();
                        }),
                    )),
            );

        if let Some(err) = last_error {
            container =
                container.child(alert_box(err.clone(), palette.danger_soft, palette.danger));
        }

        container = container.child(list);

        if let Some(preview) = selected_preview {
            container = container.child(
                div()
                    .h(px(190.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_x_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(preview.path.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(palette.text_muted)
                                    .child(format_bytes(preview.size)),
                            ),
                    )
                    .child(
                        div()
                            .id("file-preview-body")
                            .flex_1()
                            .overflow_y_scroll()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(preview.body.clone()),
                    ),
            );
        }

        container.into_any_element()
    }

    fn render_remote_profile_tab(
        &self,
        tab: &WorkspaceTab,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TabKind::RemoteProfile {
            profile,
            probe_report,
            plugin_required_id,
            last_error,
        } = &tab.kind
        else {
            return div().into_any_element();
        };

        let (p_bg, p_fg) = palette.protocol_badge(profile.kind());
        let ext_id = self.external_terminal_id_for_profile(profile);
        let profile_for_ext = profile.clone();

        let mut header_actions = div()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));

        if profile.kind() == ProtocolKind::Ssh
            && let Some(term_id) = ext_id
        {
            let label = self
                .settings
                .settings()
                .find_terminal(&term_id)
                .map(|t| format!("Launch SSH in {}", t.name))
                .unwrap_or_else(|| "Launch SSH External".to_string());
            header_actions = header_actions.child(action_button(
                "remote-launch-ssh-ext",
                label,
                true,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.launch_in_external_terminal(&profile_for_ext, &term_id);
                    cx.notify();
                }),
            ));
        }

        header_actions = header_actions.child(action_button(
            "remote-probe",
            "Probe Endpoint",
            false,
            palette,
            cx.listener(|this, _, _, cx| {
                this.run_active_probe();
                cx.notify();
            }),
        ));

        let header = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(badge(profile.kind().short_label(), p_bg, p_fg))
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(palette.text_primary)
                    .child(profile.name.clone()),
            )
            .child(header_actions);

        let mut body = div()
            .id("remote-profile-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.text_primary)
                            .child(format!("Endpoint: {}", profile.endpoint_summary())),
                    )
                    .children(profile.config.tcp_target().map(|(h, p)| {
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!("TCP Target: {h}:{p}"))
                    })),
            );

        if let Some(report) = probe_report {
            let (bg, fg) = if report.reachable {
                (palette.success_soft, palette.success)
            } else {
                (palette.danger_soft, palette.danger)
            };
            body = body.child(alert_box(report.detail.clone(), bg, fg));
        }

        if let Some(err) = last_error {
            body = body.child(alert_box(err.clone(), palette.danger_soft, palette.danger));
        }

        if let Some(plugin_id) = plugin_required_id {
            let pid = plugin_id.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .bg(palette.warning_soft)
                    .border_1()
                    .border_color(palette.warning)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.warning)
                            .child(format!(
                                "On-Demand Plugin Required: {plugin_id}"
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_primary)
                            .child(
                                "To keep rtermx lightweight, SFTP/SMB/S3 transports live in installable plugins. Install and enable the plugin to connect and browse files directly inside this workspace.",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(action_button(
                                "remote-install-plugin",
                                format!("Install {pid}"),
                                true,
                                palette,
                                cx.listener(move |this, _, _, cx| {
                                    if this.install_catalog_plugin(&pid) {
                                        this.retry_active_remote_profile();
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(
                                "remote-open-plugins",
                                "Open Plugin Manager",
                                false,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.open_plugins_manager_tab();
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(
                                "remote-retry-connect",
                                "Retry Connect",
                                false,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.retry_active_remote_profile();
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }

        body.into_any_element()
    }

    fn render_terminals_manager_tab(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_embedded_default = self.settings.settings().default_terminal.is_embedded();
        let active_ext_id = self
            .settings
            .settings()
            .default_terminal
            .external_id()
            .map(ToString::to_string);

        let mut list = div().flex().flex_col().gap(px(8.0));

        // Built-in GPUI embedded option
        list = list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(palette.bg_surface)
                .border_1()
                .border_color(if is_embedded_default {
                    palette.border_focus
                } else {
                    palette.border
                })
                .child(badge("BUILT-IN", palette.accent_soft, palette.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("Embedded GPUI Terminal (VT100)"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("Runs inside rtermx tabs via portable-pty + pure-Rust vt100 engine (future libghostty-vt ready)."),
                        ),
                )
                .child(action_button(
                    "term-set-default-embedded",
                    if is_embedded_default {
                        "Default ✓"
                    } else {
                        "Set Default"
                    },
                    is_embedded_default,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.set_default_terminal(TerminalTarget::Embedded);
                        cx.notify();
                    }),
                )),
        );

        let sample_local = LocalTerminalConfig {
            working_dir: Some(PathBuf::from("/workspace")),
            ..LocalTerminalConfig::default()
        };

        for item in &self.detected_terminals {
            let term = &item.profile;
            let is_default = active_ext_id.as_deref() == Some(term.id.as_str());
            let term_id_default = term.id.clone();
            let term_id_delete = term.id.clone();
            let preview_cmd = build_local_launch_spec(term, &sample_local, Some("rtermx"))
                .map(|s| s.display_command())
                .unwrap_or_else(|e| e.to_string());

            let (det_label, det_bg, det_fg) = if item.available {
                (
                    format!(
                        "Installed ({})",
                        item.resolved_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ),
                    palette.success_soft,
                    palette.success,
                )
            } else {
                (
                    "Not Detected".to_string(),
                    palette.neutral_soft,
                    palette.text_muted,
                )
            };

            let mut row_actions = div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(action_button(
                    SharedString::from(format!("term-default-{}", term.id)),
                    if is_default {
                        "Default ✓"
                    } else {
                        "Set Default"
                    },
                    is_default,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.set_default_terminal(TerminalTarget::external(
                            term_id_default.clone(),
                        ));
                        cx.notify();
                    }),
                ));

            if !term.builtin {
                row_actions = row_actions.child(
                    div()
                        .id(SharedString::from(format!("term-del-{}", term.id)))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(palette.danger_soft)
                        .text_xs()
                        .text_color(palette.danger)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_custom_terminal(&term_id_delete);
                            cx.notify();
                        }))
                        .child("Delete"),
                );
            }

            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(if is_default {
                        palette.border_focus
                    } else {
                        palette.border
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(badge(
                                        if term.builtin { "PRESET" } else { "CUSTOM" },
                                        palette.neutral_soft,
                                        palette.text_secondary,
                                    ))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(format!("{} ({})", term.name, term.id)),
                                    )
                                    .child(badge(det_label, det_bg, det_fg)),
                            )
                            .child(row_actions),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .overflow_x_hidden()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!("Launch command: {preview_cmd}")),
                    ),
            );
        }

        // Custom terminal creation form
        let mut custom_form = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(6.0))
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child("Add or Override Custom Terminal (e.g. Ghostty Nightly / custom wrapper)"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(self.render_row_input_box(
                        "custom-term-name",
                        FocusedTarget::CustomTermName,
                        &self.custom_term_draft.name,
                        "Display Name (e.g. Ghostty Custom)",
                        palette,
                        cx,
                    ))
                    .child(self.render_row_input_box(
                        "custom-term-id",
                        FocusedTarget::CustomTermId,
                        &self.custom_term_draft.id,
                        "ID (optional, e.g. ghostty-dev)",
                        palette,
                        cx,
                    )),
            )
            .child(self.render_col_input_box(
                "custom-term-program",
                FocusedTarget::CustomTermProgram,
                &self.custom_term_draft.program,
                "Executable Path (e.g. /Applications/Ghostty.app/Contents/MacOS/ghostty or ghostty)",
                palette,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(self.render_row_input_box(
                        "custom-term-base-args",
                        FocusedTarget::CustomTermBaseArgs,
                        &self.custom_term_draft.base_args,
                        "Base Args (optional)",
                        palette,
                        cx,
                    ))
                    .child(self.render_row_input_box(
                        "custom-term-cwd-args",
                        FocusedTarget::CustomTermCwdArgs,
                        &self.custom_term_draft.working_dir_args,
                        "Working Dir Flag (--working-directory={cwd})",
                        palette,
                        cx,
                    ))
                    .child(self.render_row_input_box(
                        "custom-term-exec-args",
                        FocusedTarget::CustomTermExecArgs,
                        &self.custom_term_draft.exec_args,
                        "Exec Flag (-e or --)",
                        palette,
                        cx,
                    )),
            );

        if let Some(err) = &self.custom_term_draft.error {
            custom_form =
                custom_form.child(alert_box(err.clone(), palette.danger_soft, palette.danger));
        }

        custom_form =
            custom_form.child(div().flex().flex_row().justify_end().child(action_button(
                "custom-term-save",
                "Save Custom Terminal",
                true,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.save_custom_terminal_draft();
                    cx.notify();
                }),
            )));

        div()
            .id("terminals-manager-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child("Custom Terminals"),
                    )
                    .child(action_button(
                        "term-redetect",
                        "Re-detect Installed",
                        false,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.refresh_detected_terminals();
                            this.status_message = "Refreshed local terminal detection".to_string();
                            cx.notify();
                        }),
                    )),
            )
            .child(list)
            .child(custom_form)
            .into_any_element()
    }

    fn render_plugins_manager_tab(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (plugins_dir, records) = match self.plugin_manager.lock() {
            Ok(mgr) => (mgr.plugins_dir().display().to_string(), mgr.records()),
            Err(_) => ("<unavailable>".to_string(), Vec::new()),
        };

        let mut list = div().flex().flex_col().gap(px(8.0));
        for rec in records {
            let (s_bg, s_fg) = match &rec.status {
                PluginInstallStatus::InstalledEnabled => (palette.success_soft, palette.success),
                PluginInstallStatus::InstalledDisabled => {
                    (palette.neutral_soft, palette.text_muted)
                }
                PluginInstallStatus::NotInstalled => (palette.warning_soft, palette.warning),
                PluginInstallStatus::ChecksumMismatch { .. }
                | PluginInstallStatus::IncompatibleApi { .. }
                | PluginInstallStatus::UnsafePath(_)
                | PluginInstallStatus::MissingEntrypoint => (palette.danger_soft, palette.danger),
            };

            let mut proto_badges = div().flex().flex_row().gap(px(4.0));
            for kind in &rec.protocols {
                let (bg, fg) = palette.protocol_badge(*kind);
                proto_badges = proto_badges.child(badge(kind.short_label(), bg, fg));
            }

            let mut actions = div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            let pid_install = rec.id.clone();
            let pid_toggle = rec.id.clone();
            let pid_remove = rec.id.clone();

            match &rec.status {
                PluginInstallStatus::NotInstalled => {
                    actions = actions.child(action_button(
                        SharedString::from(format!("plugin-install-{}", rec.id)),
                        "Install On-Demand",
                        true,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.install_catalog_plugin(&pid_install);
                            cx.notify();
                        }),
                    ));
                }
                PluginInstallStatus::InstalledEnabled => {
                    actions = actions
                        .child(action_button(
                            SharedString::from(format!("plugin-disable-{}", rec.id)),
                            "Disable",
                            false,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.set_plugin_enabled(&pid_toggle, false);
                                cx.notify();
                            }),
                        ))
                        .child(action_button(
                            SharedString::from(format!("plugin-uninstall-{}", rec.id)),
                            "Uninstall",
                            false,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.uninstall_plugin(&pid_remove);
                                cx.notify();
                            }),
                        ));
                }
                PluginInstallStatus::InstalledDisabled => {
                    actions = actions
                        .child(action_button(
                            SharedString::from(format!("plugin-enable-{}", rec.id)),
                            "Enable",
                            true,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.set_plugin_enabled(&pid_toggle, true);
                                cx.notify();
                            }),
                        ))
                        .child(action_button(
                            SharedString::from(format!("plugin-uninstall-{}", rec.id)),
                            "Uninstall",
                            false,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.uninstall_plugin(&pid_remove);
                                cx.notify();
                            }),
                        ));
                }
                PluginInstallStatus::ChecksumMismatch { .. }
                | PluginInstallStatus::IncompatibleApi { .. }
                | PluginInstallStatus::UnsafePath(_)
                | PluginInstallStatus::MissingEntrypoint => {
                    if rec.from_catalog {
                        actions = actions.child(action_button(
                            SharedString::from(format!("plugin-reinstall-{}", rec.id)),
                            "Reinstall",
                            true,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.install_catalog_plugin(&pid_install);
                                cx.notify();
                            }),
                        ));
                    }
                    actions = actions.child(action_button(
                        SharedString::from(format!("plugin-uninstall-{}", rec.id)),
                        "Uninstall",
                        false,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.uninstall_plugin(&pid_remove);
                            cx.notify();
                        }),
                    ));
                }
            }

            let size_note = rec
                .estimated_size_kb
                .map(|kb| format!("~{:.1} MB", kb as f64 / 1024.0))
                .unwrap_or_else(|| "local".to_string());

            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(proto_badges)
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(format!("{} v{}", rec.name, rec.version)),
                                    )
                                    .child(badge(
                                        size_note,
                                        palette.neutral_soft,
                                        palette.text_muted,
                                    ))
                                    .child(badge(rec.status.label(), s_bg, s_fg)),
                            )
                            .child(actions),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(format!("{} — ID: {}", rec.description, rec.id)),
                    ),
            );
        }

        div()
            .id("plugins-manager-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child("Protocol Plugins (On-Demand)"),
                    )
                    .child(action_button(
                        "plugins-rescan",
                        "Rescan Directory",
                        false,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.rescan_plugins();
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(format!(
                        "Lightweight core mode: SFTP, SMB, and S3 run as isolated, SHA-256 verified NDJSON JSON-RPC plugins loaded from {plugins_dir}"
                    )),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("Load On-Demand Plugin Catalog URL (TOML / JSON)"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.render_row_input_box(
                                "plugin-catalog-url-input",
                                FocusedTarget::PluginCatalogUrl,
                                &self.plugin_catalog_url_input,
                                "https://.../catalog.toml or file:///path/to/catalog.json",
                                palette,
                                cx,
                            ))
                            .child(action_button(
                                "plugin-load-catalog",
                                "Load Catalog",
                                true,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    let url = this.plugin_catalog_url_input.trim().to_string();
                                    this.refresh_plugin_catalog_from_url(url);
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("Install Local Plugin Directory (plugin.toml + binary)"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.render_row_input_box(
                                "plugin-local-dir-input",
                                FocusedTarget::PluginLocalDir,
                                &self.plugin_local_dir_input,
                                "/path/to/plugin-folder",
                                palette,
                                cx,
                            ))
                            .child(action_button(
                                "plugin-install-local",
                                "Install Local",
                                true,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    let dir = this.plugin_local_dir_input.trim().to_string();
                                    if !dir.is_empty() {
                                        this.install_local_plugin_dir(dir);
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_new_profile_modal(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut proto_row = div().flex().flex_row().gap(px(6.0));
        for &kind in ProtocolKind::ALL {
            let active = self.draft.protocol == kind;
            proto_row = proto_row.child(action_button(
                SharedString::from(format!("modal-proto-{}", kind.scheme())),
                kind.short_label(),
                active,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.draft.set_protocol(kind);
                    cx.notify();
                }),
            ));
        }

        let mut fields = div().flex().flex_col().gap(px(8.0)).child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(self.render_row_input_box(
                    "modal-profile-name",
                    FocusedTarget::ProfileName,
                    &self.draft.name,
                    "Profile Name (optional, e.g. Prod Bastion)",
                    palette,
                    cx,
                ))
                .child(self.render_row_input_box(
                    "modal-profile-group",
                    FocusedTarget::ProfileGroup,
                    &self.draft.group,
                    "Group (optional)",
                    palette,
                    cx,
                )),
        );

        match self.draft.protocol {
            ProtocolKind::LocalTerminal => {
                fields = fields
                    .child(self.render_col_input_box(
                        "modal-local-shell",
                        FocusedTarget::ProfileLocalShell,
                        &self.draft.local_shell,
                        "Shell Override (blank = system default)",
                        palette,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "modal-local-cwd",
                        FocusedTarget::ProfileLocalCwd,
                        &self.draft.local_working_dir,
                        "Working Directory (optional)",
                        palette,
                        cx,
                    ))
                    .child(self.render_terminal_override_row(palette, cx));
            }
            ProtocolKind::Ssh => {
                fields = fields
                    .child(self.render_host_port_user(palette, cx))
                    .child(self.render_col_input_box(
                        "modal-key-path",
                        FocusedTarget::ProfileKeyPath,
                        &self.draft.key_path,
                        "Private Key Path (blank = SSH Agent)",
                        palette,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "modal-jump-host",
                        FocusedTarget::ProfileJumpHost,
                        &self.draft.jump_host,
                        "Jump Host / Bastion (optional, e.g. user@bastion)",
                        palette,
                        cx,
                    ))
                    .child(self.render_terminal_override_row(palette, cx));
            }
            ProtocolKind::Sftp => {
                fields = fields
                    .child(self.render_host_port_user(palette, cx))
                    .child(self.render_col_input_box(
                        "modal-remote-path",
                        FocusedTarget::ProfileRemotePath,
                        &self.draft.remote_path,
                        "Remote Path (/)",
                        palette,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "modal-sftp-key",
                        FocusedTarget::ProfileKeyPath,
                        &self.draft.key_path,
                        "Private Key Path (blank = SSH Agent)",
                        palette,
                        cx,
                    ));
            }
            ProtocolKind::Smb => {
                fields = fields
                    .child(self.render_host_port_user(palette, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.render_row_input_box(
                                "modal-smb-share",
                                FocusedTarget::ProfileSmbShare,
                                &self.draft.smb_share,
                                "SMB Share Name",
                                palette,
                                cx,
                            ))
                            .child(self.render_row_input_box(
                                "modal-smb-domain",
                                FocusedTarget::ProfileSmbDomain,
                                &self.draft.smb_domain,
                                "Domain (optional)",
                                palette,
                                cx,
                            )),
                    )
                    .child(self.render_col_input_box(
                        "modal-smb-path",
                        FocusedTarget::ProfileRemotePath,
                        &self.draft.remote_path,
                        "Remote Path (/)",
                        palette,
                        cx,
                    ));
            }
            ProtocolKind::S3 => {
                fields = fields
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(self.render_row_input_box(
                                "modal-s3-bucket",
                                FocusedTarget::ProfileS3Bucket,
                                &self.draft.s3_bucket,
                                "Bucket",
                                palette,
                                cx,
                            ))
                            .child(self.render_row_input_box(
                                "modal-s3-region",
                                FocusedTarget::ProfileS3Region,
                                &self.draft.s3_region,
                                "Region (us-east-1)",
                                palette,
                                cx,
                            )),
                    )
                    .child(self.render_col_input_box(
                        "modal-s3-endpoint",
                        FocusedTarget::ProfileS3Endpoint,
                        &self.draft.s3_endpoint,
                        "Custom Endpoint URL (optional: MinIO / R2 / OSS)",
                        palette,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "modal-s3-prefix",
                        FocusedTarget::ProfileS3Prefix,
                        &self.draft.s3_prefix,
                        "Key Prefix (optional)",
                        palette,
                        cx,
                    ))
                    .child(div().flex().flex_row().items_center().gap(px(8.0)).child(
                        action_button(
                            "modal-s3-path-style",
                            if self.draft.s3_path_style {
                                "Force Path Style: ON ✓"
                            } else {
                                "Force Path Style: OFF"
                            },
                            self.draft.s3_path_style,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.draft.s3_path_style = !this.draft.s3_path_style;
                                cx.notify();
                            }),
                        ),
                    ));
            }
        }

        if let Some(err) = &self.draft.error {
            fields = fields.child(alert_box(err.clone(), palette.danger_soft, palette.danger));
        }

        div()
            .id("new-profile-modal-backdrop")
            .debug_selector(|| "new-profile-modal-backdrop".to_string())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00000099))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_new_profile_modal();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("new-profile-modal-card")
                    .debug_selector(|| "new-profile-modal-card".to_string())
                    .w(px(540.0))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .p(px(18.0))
                    .rounded(px(10.0))
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(palette.text_primary)
                            .child("New Connection Profile"),
                    )
                    .child(proto_row)
                    .child(fields)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(action_button(
                                "modal-cancel",
                                "Cancel",
                                false,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.close_new_profile_modal();
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(
                                "modal-save",
                                "Save Profile",
                                true,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.save_new_profile();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_host_port_user(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(self.render_row_input_box(
                        "modal-host",
                        FocusedTarget::ProfileHost,
                        &self.draft.host,
                        "Host (10.0.0.1 or server.example.com)",
                        palette,
                        cx,
                    ))
                    .child(div().w(px(96.0)).flex_shrink_0().flex().flex_row().child(
                        self.render_row_input_box(
                            "modal-port",
                            FocusedTarget::ProfilePort,
                            &self.draft.port,
                            "Port",
                            palette,
                            cx,
                        ),
                    )),
            )
            .child(self.render_col_input_box(
                "modal-username",
                FocusedTarget::ProfileUsername,
                &self.draft.username,
                "Username",
                palette,
                cx,
            ))
            .into_any_element()
    }

    fn render_terminal_override_row(
        &self,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child("Terminal:"),
            )
            .child(action_button(
                "modal-term-default",
                "Global Default",
                self.draft.terminal_target.is_none(),
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.terminal_target = None;
                    cx.notify();
                }),
            ))
            .child(action_button(
                "modal-term-embedded",
                "Embedded",
                self.draft.terminal_target == Some(TerminalTarget::Embedded),
                palette,
                cx.listener(|this, _, _, cx| {
                    this.draft.terminal_target = Some(TerminalTarget::Embedded);
                    cx.notify();
                }),
            ));

        for term in self.settings.settings().all_terminals() {
            let tid = term.id.clone();
            let active = self
                .draft
                .terminal_target
                .as_ref()
                .and_then(|t| t.external_id())
                == Some(term.id.as_str());
            row = row.child(action_button(
                SharedString::from(format!("modal-term-{}", term.id)),
                term.name,
                active,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.draft.terminal_target = Some(TerminalTarget::external(tid.clone()));
                    cx.notify();
                }),
            ));
        }

        row.into_any_element()
    }

    fn render_status_bar(&self, palette: ThemePalette) -> AnyElement {
        let ready_plugins = self
            .plugin_manager
            .lock()
            .map(|mgr| {
                mgr.installed_plugins()
                    .into_iter()
                    .filter(|p| p.status.is_ready())
                    .count()
            })
            .unwrap_or(0);

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(5.0))
            .bg(palette.bg_surface)
            .border_t_1()
            .border_color(palette.border)
            .text_xs()
            .text_color(palette.text_muted)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_x_hidden()
                    .whitespace_nowrap()
                    .child(self.status_message.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "status-bar-summary".to_string())
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(format!(
                        "Profiles: {}  |  Tabs: {}  |  Active Plugins: {}",
                        self.store.len(),
                        self.tabs.len(),
                        ready_plugins
                    )),
            )
            .into_any_element()
    }
}

impl Focusable for RtermxApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RtermxApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Dynamically synchronize active embedded PTY grid dimensions with window size.
        if let Some(tab) = self.active_tab()
            && matches!(tab.kind, TabKind::LocalTerminal { .. })
        {
            let vp = window.viewport_size();
            let vp_w = f32::from(vp.width);
            let vp_h = f32::from(vp.height);
            if vp_w > 360.0 && vp_h > 240.0 {
                let font_size = self.settings.settings().embedded_font_size.clamp(8.0, 36.0);
                let avail_w = (vp_w - 290.0 - 48.0).max(80.0);
                let avail_h = (vp_h - 190.0).max(60.0);
                let cols = (avail_w / (font_size * 0.62)).floor() as u16;
                let rows = (avail_h / (font_size * 1.45)).floor() as u16;
                tab.resize_terminal(TerminalSize::clamped(cols, rows));
            }
        }

        let palette = ThemePalette::for_mode(self.is_dark_mode());

        let active_viewport = match self.active_tab.and_then(|idx| self.tabs.get(idx)) {
            Some(tab) => match &tab.kind {
                TabKind::LocalTerminal { .. } => self.render_terminal_tab(tab, palette, cx),
                TabKind::FileBrowser { .. } => self.render_file_browser_tab(tab, palette, cx),
                TabKind::RemoteProfile { .. } => self.render_remote_profile_tab(tab, palette, cx),
                TabKind::TerminalsManager => self.render_terminals_manager_tab(palette, cx),
                TabKind::PluginsManager => self.render_plugins_manager_tab(palette, cx),
            },
            None => self.render_welcome(palette, cx),
        };

        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.bg_window)
            .text_color(palette.text_primary)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(self.render_top_bar(palette, cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(palette, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(self.render_tab_strip(palette, cx))
                            .child(active_viewport),
                    ),
            )
            .child(self.render_status_bar(palette));

        if self.show_new_profile_modal {
            root = root.child(self.render_new_profile_modal(palette, cx));
        }

        root
    }
}

fn badge(label: impl Into<SharedString>, bg: gpui::Rgba, fg: gpui::Rgba) -> AnyElement {
    div()
        .flex_shrink_0()
        .max_w_full()
        .overflow_x_hidden()
        .whitespace_nowrap()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(label.into())
        .into_any_element()
}

const PREFERRED_MONOSPACE_FAMILIES: &[&str] = &[
    "Menlo",
    "SF Mono",
    "JetBrains Mono",
    "Fira Code",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Ubuntu Mono",
    "Noto Sans Mono",
    "Noto Mono",
    "Consolas",
    "Cascadia Mono",
    "Cascadia Code",
    "Courier New",
    "Courier",
    "FreeMono",
    "Cousine",
    "Hack",
    "Inconsolata",
    "Source Code Pro",
    "IBM Plex Mono",
];

/// Resolves a configured embedded terminal font family against the fonts reported by the active
/// platform text system, falling back to an installed monospace family when a generic alias
/// (such as `"monospace"`) or unavailable font name is configured.
pub fn resolve_terminal_font_family(configured: &str, available_fonts: &[String]) -> String {
    let trimmed = configured.trim();
    if available_fonts.is_empty() {
        return trimmed.to_string();
    }

    let is_generic_alias = trimmed.eq_ignore_ascii_case("monospace")
        || trimmed.eq_ignore_ascii_case("sans-serif")
        || trimmed.eq_ignore_ascii_case("serif");

    if !is_generic_alias {
        if let Some(exact) = available_fonts.iter().find(|f| f.as_str() == trimmed) {
            return exact.clone();
        }
        if let Some(ci) = available_fonts
            .iter()
            .find(|f| f.eq_ignore_ascii_case(trimmed))
        {
            return ci.clone();
        }
    }

    for candidate in PREFERRED_MONOSPACE_FAMILIES {
        if let Some(found) = available_fonts
            .iter()
            .find(|f| f.eq_ignore_ascii_case(candidate))
        {
            return found.clone();
        }
    }

    if let Some(mono) = available_fonts.iter().find(|f| {
        let lower = f.to_ascii_lowercase();
        lower.contains("mono")
            || lower.contains("courier")
            || lower.contains("consolas")
            || lower.contains("menlo")
    }) {
        return mono.clone();
    }

    trimmed.to_string()
}

/// Splits a terminal screen row at a 0-based VT100 display column (`cursor_col`) into
/// `(before, cursor_cell, after)`, respecting Unicode character display widths (such as
/// 2-column CJK ideographs and 0-width combining marks) and padding with spaces when
/// `cursor_col` extends past the trimmed end of `line`.
pub fn split_line_at_display_col(line: &str, cursor_col: usize) -> (String, String, String) {
    let mut before = String::new();
    let mut cursor = String::new();
    let mut after = String::new();

    enum Phase {
        Before,
        InCursor,
        After,
    }

    let mut phase = Phase::Before;
    let mut col = 0usize;

    for ch in line.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        match phase {
            Phase::Before => {
                if w == 0 {
                    before.push(ch);
                } else if col + w <= cursor_col {
                    before.push(ch);
                    col += w;
                } else {
                    cursor.push(ch);
                    col += w;
                    phase = Phase::InCursor;
                }
            }
            Phase::InCursor => {
                if w == 0 {
                    cursor.push(ch);
                } else {
                    after.push(ch);
                    phase = Phase::After;
                }
            }
            Phase::After => {
                after.push(ch);
            }
        }
    }

    if cursor.is_empty() {
        if cursor_col > col {
            for _ in 0..(cursor_col - col) {
                before.push(' ');
            }
        }
        cursor.push(' ');
    }

    (before, cursor, after)
}

fn alert_box(message: impl Into<SharedString>, bg: gpui::Rgba, fg: gpui::Rgba) -> AnyElement {
    div()
        .p(px(10.0))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(fg)
        .text_xs()
        .text_color(fg)
        .child(message.into())
        .into_any_element()
}

fn action_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    palette: ThemePalette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id_str: SharedString = id.into();
    let selector = id_str.to_string();
    div()
        .id(id_str)
        .debug_selector(move || selector)
        .flex_shrink_0()
        .whitespace_nowrap()
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(if primary {
            palette.accent
        } else {
            palette.bg_elevated
        })
        .border_1()
        .border_color(if primary {
            palette.accent
        } else {
            palette.border
        })
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(if primary {
            palette.text_on_accent
        } else {
            palette.text_primary
        })
        .cursor_pointer()
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

/// Translates GPUI [`KeyDownEvent`]s into VT100/ANSI PTY byte sequences for direct interactive
/// keyboard input in the embedded terminal viewport.
fn key_event_to_pty_bytes(event: &KeyDownEvent) -> Option<Vec<u8>> {
    let key = event.keystroke.key.as_str();
    let mods = event.keystroke.modifiers;

    if mods.control && !mods.alt && !mods.platform {
        if key.len() == 1 {
            let byte = key.as_bytes()[0].to_ascii_lowercase();
            if byte.is_ascii_lowercase() {
                return Some(vec![byte - b'a' + 1]);
            }
            return match byte {
                b'[' => Some(vec![0x1b]),
                b'\\' => Some(vec![0x1c]),
                b']' => Some(vec![0x1d]),
                b'^' | b'6' => Some(vec![0x1e]),
                b'_' | b'-' => Some(vec![0x1f]),
                _ => None,
            };
        }
        return None;
    }

    if mods.platform {
        return None;
    }

    match key {
        "enter" => Some(vec![b'\r']),
        "space" => Some(vec![b' ']),
        "backspace" => Some(if mods.alt {
            vec![0x1b, 0x7f]
        } else {
            vec![0x7f]
        }),
        "tab" => Some(vec![b'\t']),
        "escape" => Some(vec![0x1b]),
        "up" => Some(b"\x1b[A".to_vec()),
        "down" => Some(b"\x1b[B".to_vec()),
        "right" => Some(b"\x1b[C".to_vec()),
        "left" => Some(b"\x1b[D".to_vec()),
        "home" => Some(b"\x1b[H".to_vec()),
        "end" => Some(b"\x1b[F".to_vec()),
        "pageup" => Some(b"\x1b[5~".to_vec()),
        "pagedown" => Some(b"\x1b[6~".to_vec()),
        "insert" => Some(b"\x1b[2~".to_vec()),
        "delete" => Some(b"\x1b[3~".to_vec()),
        _ => {
            if mods.alt && key.len() == 1 {
                let ch = key.chars().next()?;
                if ch.is_ascii_graphic() {
                    let out = if mods.shift {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    return Some(vec![0x1b, out as u8]);
                }
            }
            if let Some(s) = event
                .keystroke
                .key_char
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                Some(s.as_bytes().to_vec())
            } else if key.len() == 1 {
                let ch = key.chars().next()?;
                let out = if mods.shift {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                };
                Some(out.to_string().into_bytes())
            } else {
                None
            }
        }
    }
}
