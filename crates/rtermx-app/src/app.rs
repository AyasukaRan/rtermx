use std::sync::Arc;

use cpui::{App, Appearance, Color, Options, Tone, Ui, Waker};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, ProtocolKind, RemoteFs,
    ShellSession, parse_quick_uri,
};
use rtermx_protocols::{BackendStatus, LocalFs, describe_protocol};
use rtermx_terminal::WakeCallback;

use crate::form::ConnectionDraft;
use crate::session_tab::{TabKind, WorkspaceTab, format_bytes};

const NEW_PROFILE_DIALOG_ID: &str = "new-connection-dialog";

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

/// Main `rtermx` desktop application built with `cpui`.
pub struct RtermxApp {
    store: ProfileStore,
    filter: ProtocolFilter,
    search_query: String,
    quick_uri: String,
    sidebar_width: f32,
    tabs: Vec<WorkspaceTab>,
    active_tab: Option<usize>,
    next_tab_id: u64,
    draft: ConnectionDraft,
    open_new_dialog: bool,
    dark_mode: bool,
    appearance_synced: bool,
    status_message: String,
}

impl RtermxApp {
    /// Creates an application backed by the given [`ProfileStore`].
    pub fn new(store: ProfileStore) -> Self {
        Self {
            store,
            filter: ProtocolFilter::All,
            search_query: String::new(),
            quick_uri: String::new(),
            sidebar_width: 280.0,
            tabs: Vec::new(),
            active_tab: None,
            next_tab_id: 1,
            draft: ConnectionDraft::default(),
            open_new_dialog: false,
            dark_mode: true,
            appearance_synced: false,
            status_message: "Ready — Local PTY, SSH, SFTP, SMB, and S3 workspace".to_string(),
        }
    }

    /// Loads persisted profiles from the platform config directory, falling back to starter profiles.
    pub fn load_default() -> Self {
        match ProfileStore::default_config_path() {
            Some(path) => match ProfileStore::load_or_default(&path) {
                Ok(store) => Self::new(store),
                Err(err) => {
                    let mut app = Self::new(ProfileStore::with_starter_profiles());
                    app.status_message = format!(
                        "Loaded starter profiles (could not read {} : {err})",
                        path.display()
                    );
                    app
                }
            },
            None => Self::new(ProfileStore::with_starter_profiles()),
        }
    }

    pub fn store(&self) -> &ProfileStore {
        &self.store
    }

    pub fn tabs(&self) -> &[WorkspaceTab] {
        &self.tabs
    }

    pub fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.active_tab.and_then(|idx| self.tabs.get(idx))
    }

    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    pub fn is_dark_mode(&self) -> bool {
        self.dark_mode
    }

    pub fn filter(&self) -> ProtocolFilter {
        self.filter
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn make_wake(waker: Waker) -> WakeCallback {
        Arc::new(move || waker.wake())
    }

    fn open_profile(&mut self, profile: ConnectionProfile, waker: Waker) {
        let id = self.alloc_tab_id();
        match &profile.config {
            ConnectionConfig::LocalTerminal(cfg) => {
                match WorkspaceTab::open_local_terminal(
                    id,
                    profile.name.clone(),
                    cfg.clone(),
                    Some(Self::make_wake(waker)),
                ) {
                    Ok(tab) => {
                        self.tabs.push(tab);
                        self.active_tab = Some(self.tabs.len() - 1);
                        self.status_message = format!("Opened local terminal '{}'", profile.name);
                    }
                    Err(err) => {
                        self.status_message = format!("Failed to open terminal: {err}");
                    }
                }
            }
            _ => {
                let endpoint = profile.endpoint_summary();
                let tab = WorkspaceTab::open_remote_profile(id, profile);
                self.tabs.push(tab);
                self.active_tab = Some(self.tabs.len() - 1);
                self.status_message = format!("Opened {endpoint}");
            }
        }
    }

    fn open_quick_uri(&mut self, waker: Waker) {
        let raw = self.quick_uri.trim().to_string();
        if raw.is_empty() {
            self.status_message = "Enter a quick URI (e.g. ssh://user@host, sftp://..., smb://host/share, s3://bucket, local://)".to_string();
            return;
        }
        match parse_quick_uri(&raw) {
            Ok(profile) => {
                self.quick_uri.clear();
                self.open_profile(profile, waker);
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
        self.status_message = format!("Browsing local directory {root}");
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        self.active_tab = if self.tabs.is_empty() {
            None
        } else {
            Some(idx.min(self.tabs.len() - 1))
        };
        self.status_message = format!("Closed '{}'", removed.title);
    }

    fn persist_store(&mut self) {
        if let Err(err) = self.store.save() {
            self.status_message = format!("Saved in memory, disk write failed: {err}");
        }
    }

    fn render_top_bar(&mut self, ui: &mut Ui<'_>) {
        let waker = ui.waker();
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .gap(8)
            .items_center()
            .bg_surface()
            .bordered()
            .children(|ui| {
                ui.heading("rtermx");
                ui.badge("CPUI").tone(Tone::Accent);
                ui.vertical_separator();

                let quick_submitted = ui
                    .text_input(&mut self.quick_uri)
                    .placeholder("Quick URI: ssh://user@host  sftp://...  smb://host/share  s3://bucket  local://")
                    .aria_label("Quick Connect URI")
                    .w_fill()
                    .submitted();
                if quick_submitted || ui.button("Connect").primary().small().clicked() {
                    self.open_quick_uri(waker.clone());
                }

                if ui.button("Local Shell").outline().small().clicked() {
                    let profile = ConnectionProfile::new(
                        "quick-local",
                        format!("Local Shell #{}", self.next_tab_id),
                        ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
                    );
                    self.open_profile(profile, waker.clone());
                }

                if ui.button("Local Files").outline().small().clicked() {
                    self.open_local_files_tab(LocalFs::user_home());
                }

                if ui.button("New Profile").outline().small().clicked() {
                    self.draft = ConnectionDraft::for_protocol(
                        self.filter.as_option().unwrap_or(ProtocolKind::Ssh),
                    );
                    self.open_new_dialog = true;
                }

                let theme_label = if self.dark_mode { "Light" } else { "Dark" };
                if ui.button(theme_label).ghost().small().clicked() {
                    self.dark_mode = !self.dark_mode;
                    ui.set_appearance(if self.dark_mode {
                        Appearance::Dark
                    } else {
                        Appearance::Light
                    });
                }
            });
    }

    fn render_sidebar(&mut self, ui: &mut Ui<'_>) {
        let waker = ui.waker();
        let mut open_candidate: Option<ConnectionProfile> = None;
        let mut delete_candidate: Option<String> = None;

        ui.column().fill().p(10).gap(8).bg_surface().children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text("Connections").font_semibold();
                ui.spacer();
                ui.badge(format!("{}", self.store.len()))
                    .tone(Tone::Neutral);
            });

            ui.text_input(&mut self.search_query)
                .placeholder("Filter profiles...")
                .aria_label("Filter Profiles")
                .w_fill();

            ui.row().w_fill().flex_wrap().gap(4).children(|ui| {
                let filters = [
                    (ProtocolFilter::All, "All"),
                    (ProtocolFilter::Only(ProtocolKind::LocalTerminal), "Local"),
                    (ProtocolFilter::Only(ProtocolKind::Ssh), "SSH"),
                    (ProtocolFilter::Only(ProtocolKind::Sftp), "SFTP"),
                    (ProtocolFilter::Only(ProtocolKind::Smb), "SMB"),
                    (ProtocolFilter::Only(ProtocolKind::S3), "S3"),
                ];
                for (filter_val, label) in filters {
                    let active = self.filter == filter_val;
                    let clicked = if active {
                        ui.button(label).primary().small().clicked()
                    } else {
                        ui.button(label).ghost().small().clicked()
                    };
                    if clicked {
                        self.filter = filter_val;
                    }
                }
            });

            ui.separator();

            let visible: Vec<ConnectionProfile> = self
                .store
                .filter(self.filter.as_option(), &self.search_query)
                .into_iter()
                .cloned()
                .collect();

            ui.scroll().fill().children(|ui| {
                ui.column().w_fill().gap(6).children(|ui| {
                    if visible.is_empty() {
                        ui.text("No matching profiles.").text_sm().muted();
                    }
                    for profile in &visible {
                        ui.key(&profile.id, |ui| {
                            ui.column()
                                .w_fill()
                                .p(8)
                                .gap(4)
                                .rounded_md()
                                .bordered()
                                .children(|ui| {
                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.badge(profile.kind().short_label())
                                            .tone(protocol_tone(profile.kind()));
                                        ui.text(&profile.name).font_medium().truncate();
                                    });
                                    ui.text(profile.endpoint_summary())
                                        .mono()
                                        .text_sm()
                                        .muted()
                                        .truncate();
                                    ui.row().w_fill().gap(6).children(|ui| {
                                        if ui
                                            .button("Open")
                                            .aria_label(format!("Open {}", profile.name))
                                            .outline()
                                            .small()
                                            .clicked()
                                        {
                                            open_candidate = Some(profile.clone());
                                        }
                                        ui.spacer();
                                        if ui
                                            .button("Delete")
                                            .aria_label(format!("Delete {}", profile.name))
                                            .ghost()
                                            .danger()
                                            .small()
                                            .clicked()
                                        {
                                            delete_candidate = Some(profile.id.clone());
                                        }
                                    });
                                });
                        });
                    }
                });
            });
        });

        if let Some(profile) = open_candidate {
            self.open_profile(profile, waker);
        }
        if let Some(id) = delete_candidate {
            match self.store.remove(&id) {
                Ok(removed) => {
                    self.status_message = format!("Deleted profile '{}'", removed.name);
                    self.persist_store();
                }
                Err(err) => {
                    self.status_message = err.to_string();
                }
            }
        }
    }

    fn render_workspace(&mut self, ui: &mut Ui<'_>) {
        let waker = ui.waker();
        let mut switch_to: Option<usize> = None;
        let mut close_idx: Option<usize> = None;

        ui.column().fill().children(|ui| {
            // Session tab strip
            ui.row()
                .w_fill()
                .px(10)
                .py(6)
                .gap(6)
                .items_center()
                .bg_muted()
                .children(|ui| {
                    if self.tabs.is_empty() {
                        ui.text("No active sessions — open a profile or launch Local Shell")
                            .text_sm()
                            .muted();
                    } else {
                        for (idx, tab) in self.tabs.iter().enumerate() {
                            let is_active = self.active_tab == Some(idx);
                            ui.key(tab.id, |ui| {
                                ui.row().gap(2).items_center().children(|ui| {
                                    let clicked = if is_active {
                                        ui.button(&tab.title).primary().small().clicked()
                                    } else {
                                        ui.button(&tab.title).outline().small().clicked()
                                    };
                                    if clicked {
                                        switch_to = Some(idx);
                                    }
                                    if ui
                                        .button("x")
                                        .aria_label(format!("Close {}", tab.title))
                                        .ghost()
                                        .small()
                                        .clicked()
                                    {
                                        close_idx = Some(idx);
                                    }
                                });
                            });
                        }
                    }
                });

            ui.separator();

            // Active tab viewport or welcome dashboard
            if let Some(active_idx) = self.active_tab {
                if let Some(tab) = self.tabs.get_mut(active_idx) {
                    render_active_tab(ui, tab, waker, &mut self.status_message);
                }
            } else {
                self.render_welcome(ui);
            }
        });

        if let Some(idx) = switch_to {
            self.active_tab = Some(idx);
        }
        if let Some(idx) = close_idx {
            self.close_tab(idx);
        }
    }

    fn render_welcome(&mut self, ui: &mut Ui<'_>) {
        let waker = ui.waker();
        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(24).gap(16).children(|ui| {
                ui.heading("Welcome to rtermx");
                ui.text(
                    "Multi-protocol Rust desktop client for Local Terminal, SSH, SFTP, SMB, and S3 — powered by CPUI.",
                )
                .muted();

                ui.row().gap(8).children(|ui| {
                    if ui.button("Launch Local Terminal").primary().clicked() {
                        let profile = ConnectionProfile::new(
                            "welcome-local",
                            format!("Local Shell #{}", self.next_tab_id),
                            ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
                        );
                        self.open_profile(profile, waker);
                    }
                    if ui.button("Open Local File Browser").outline().clicked() {
                        self.open_local_files_tab(LocalFs::user_home());
                    }
                    if ui.button("Create Connection Profile").outline().clicked() {
                        self.draft = ConnectionDraft::default();
                        self.open_new_dialog = true;
                    }
                });

                ui.separator();
                ui.text("Protocol Capability Matrix").font_semibold();

                ui.column().w_fill().gap(8).children(|ui| {
                    for &kind in ProtocolKind::ALL {
                        let desc = describe_protocol(kind);
                        ui.row()
                            .w_fill()
                            .p(10)
                            .gap(10)
                            .items_center()
                            .rounded_md()
                            .bordered()
                            .children(|ui| {
                                ui.badge(kind.short_label()).tone(protocol_tone(kind));
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text(kind.display_name()).font_medium();
                                    match desc.status {
                                        BackendStatus::Ready => {
                                            ui.text("Live local PTY terminal (portable-pty + vt100) and local filesystem browser ready.")
                                                .text_sm()
                                                .muted();
                                        }
                                        BackendStatus::Planned {
                                            planned_crate,
                                            summary,
                                        } => {
                                            ui.text(format!(
                                                "{summary} (planned backend: {planned_crate}; profiles, URI parser & TCP probe active)"
                                            ))
                                            .text_sm()
                                            .muted();
                                        }
                                    }
                                });
                                match desc.status {
                                    BackendStatus::Ready => {
                                        ui.badge("Ready").tone(Tone::Success);
                                    }
                                    BackendStatus::Planned { .. } => {
                                        ui.badge("Profile + Probe").tone(Tone::Warning);
                                    }
                                }
                            });
                    }
                });
            });
        });
    }

    fn render_new_connection_dialog(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.open_new_dialog) {
            ui.open_dialog(NEW_PROFILE_DIALOG_ID);
        }

        let mut close_dialog = false;
        let mut save_requested = false;

        ui.dialog(NEW_PROFILE_DIALOG_ID)
            .title("New Connection Profile")
            .children(|ui| {
                ui.column().w(440).gap(10).children(|ui| {
                    ui.text("Protocol").text_sm().font_medium();
                    let mut selected = self.draft.protocol;
                    ui.segmented(&mut selected).small().w_fill().children(|g| {
                        g.item(ProtocolKind::LocalTerminal, "Local");
                        g.item(ProtocolKind::Ssh, "SSH");
                        g.item(ProtocolKind::Sftp, "SFTP");
                        g.item(ProtocolKind::Smb, "SMB");
                        g.item(ProtocolKind::S3, "S3");
                    });
                    if selected != self.draft.protocol {
                        self.draft.set_protocol(selected);
                    }

                    ui.text("Profile Name (optional)").text_sm().muted();
                    ui.text_input(&mut self.draft.name)
                        .placeholder("e.g. Prod Bastion")
                        .aria_label("Profile Name")
                        .w_fill();

                    match self.draft.protocol {
                        ProtocolKind::LocalTerminal => {
                            ui.text("Shell Override (blank = system default)")
                                .text_sm()
                                .muted();
                            ui.text_input(&mut self.draft.local_shell)
                                .placeholder("/bin/zsh or /bin/bash")
                                .aria_label("Shell Override")
                                .w_fill();

                            ui.text("Working Directory (optional)").text_sm().muted();
                            ui.text_input(&mut self.draft.local_working_dir)
                                .placeholder("/path/to/workspace")
                                .aria_label("Working Directory")
                                .w_fill();
                        }
                        ProtocolKind::Ssh => {
                            render_host_port_user(ui, &mut self.draft);
                            ui.text("Private Key Path (blank = SSH Agent)")
                                .text_sm()
                                .muted();
                            ui.text_input(&mut self.draft.key_path)
                                .placeholder("~/.ssh/id_ed25519")
                                .aria_label("Private Key Path")
                                .w_fill();
                        }
                        ProtocolKind::Sftp => {
                            render_host_port_user(ui, &mut self.draft);
                            ui.text("Remote Path").text_sm().muted();
                            ui.text_input(&mut self.draft.remote_path)
                                .placeholder("/")
                                .aria_label("Remote Path")
                                .w_fill();
                            ui.text("Private Key Path (blank = SSH Agent)")
                                .text_sm()
                                .muted();
                            ui.text_input(&mut self.draft.key_path)
                                .placeholder("~/.ssh/id_ed25519")
                                .aria_label("Private Key Path")
                                .w_fill();
                        }
                        ProtocolKind::Smb => {
                            render_host_port_user(ui, &mut self.draft);
                            ui.row().w_fill().gap(8).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.text("Share Name").text_sm().muted();
                                    ui.text_input(&mut self.draft.smb_share)
                                        .placeholder("shared")
                                        .aria_label("SMB Share")
                                        .w_fill();
                                });
                                ui.column().w(140).gap(4).children(|ui| {
                                    ui.text("Domain (optional)").text_sm().muted();
                                    ui.text_input(&mut self.draft.smb_domain)
                                        .placeholder("WORKGROUP")
                                        .aria_label("SMB Domain")
                                        .w_fill();
                                });
                            });
                            ui.text("Remote Path").text_sm().muted();
                            ui.text_input(&mut self.draft.remote_path)
                                .placeholder("/")
                                .aria_label("Remote Path")
                                .w_fill();
                        }
                        ProtocolKind::S3 => {
                            ui.row().w_fill().gap(8).children(|ui| {
                                ui.column().w_fill().gap(4).children(|ui| {
                                    ui.text("Bucket").text_sm().muted();
                                    ui.text_input(&mut self.draft.s3_bucket)
                                        .placeholder("my-bucket")
                                        .aria_label("S3 Bucket")
                                        .w_fill();
                                });
                                ui.column().w(150).gap(4).children(|ui| {
                                    ui.text("Region").text_sm().muted();
                                    ui.text_input(&mut self.draft.s3_region)
                                        .placeholder("us-east-1")
                                        .aria_label("S3 Region")
                                        .w_fill();
                                });
                            });
                            ui.text("Custom Endpoint URL (optional: MinIO / R2 / OSS)")
                                .text_sm()
                                .muted();
                            ui.text_input(&mut self.draft.s3_endpoint)
                                .placeholder("https://s3.example.com")
                                .aria_label("S3 Endpoint")
                                .w_fill();
                            ui.text("Key Prefix (optional)").text_sm().muted();
                            ui.text_input(&mut self.draft.s3_prefix)
                                .placeholder("logs/")
                                .aria_label("S3 Prefix")
                                .w_fill();
                            ui.checkbox(
                                &mut self.draft.s3_path_style,
                                "Force path-style addressing",
                            );
                        }
                    }

                    if let Some(err) = &self.draft.error {
                        ui.alert(err).danger();
                    }

                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.spacer();
                        if ui.button("Cancel").outline().clicked() {
                            close_dialog = true;
                        }
                        if ui.button("Save Profile").primary().clicked() {
                            save_requested = true;
                        }
                    });
                });
            });

        if save_requested {
            match self.draft.build_profile(&self.store) {
                Ok(profile) => {
                    let name = profile.name.clone();
                    match self.store.add(profile) {
                        Ok(()) => {
                            self.draft.error = None;
                            self.status_message = format!("Saved profile '{name}'");
                            self.persist_store();
                            close_dialog = true;
                        }
                        Err(err) => {
                            self.draft.error = Some(err.to_string());
                        }
                    }
                }
                Err(err) => {
                    self.draft.error = Some(err.to_string());
                }
            }
        }

        if close_dialog {
            ui.close_dialog(NEW_PROFILE_DIALOG_ID);
        }
    }

    fn render_status_bar(&self, ui: &mut Ui<'_>) {
        ui.row()
            .w_fill()
            .px(12)
            .py(5)
            .gap(12)
            .items_center()
            .bg_surface()
            .bordered()
            .children(|ui| {
                ui.text(&self.status_message).text_sm().muted().truncate();
                ui.spacer();
                ui.text(format!(
                    "Profiles: {}  |  Tabs: {}",
                    self.store.len(),
                    self.tabs.len()
                ))
                .text_sm()
                .muted();
            });
    }
}

impl App for RtermxApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.appearance_synced {
            ui.set_appearance(if self.dark_mode {
                Appearance::Dark
            } else {
                Appearance::Light
            });
            self.appearance_synced = true;
        }

        ui.column().fill().children(|ui| {
            self.render_top_bar(ui);

            let mut width = self.sidebar_width;
            ui.resizable(&mut width)
                .min(220)
                .max(420)
                .first(|ui| {
                    self.render_sidebar(ui);
                })
                .second(|ui| {
                    self.render_workspace(ui);
                });
            self.sidebar_width = width;

            self.render_status_bar(ui);
        });

        self.render_new_connection_dialog(ui);
    }
}

fn render_host_port_user(ui: &mut Ui<'_>, draft: &mut ConnectionDraft) {
    ui.row().w_fill().gap(8).children(|ui| {
        ui.column().w_fill().gap(4).children(|ui| {
            ui.text("Host").text_sm().muted();
            ui.text_input(&mut draft.host)
                .placeholder("10.0.0.1 or server.example.com")
                .aria_label("Host")
                .w_fill();
        });
        ui.column().w(96).gap(4).children(|ui| {
            ui.text("Port").text_sm().muted();
            ui.text_input(&mut draft.port)
                .placeholder("22")
                .aria_label("Port")
                .w_fill();
        });
    });
    ui.text("Username").text_sm().muted();
    ui.text_input(&mut draft.username)
        .placeholder("ubuntu")
        .aria_label("Username")
        .w_fill();
}

fn render_active_tab(
    ui: &mut Ui<'_>,
    tab: &mut WorkspaceTab,
    waker: Waker,
    status_message: &mut String,
) {
    match &mut tab.kind {
        TabKind::LocalTerminal { .. } => render_terminal_tab(ui, tab, waker, status_message),
        TabKind::LocalFiles { .. } => render_local_files_tab(ui, tab, status_message),
        TabKind::RemoteProfile { .. } => render_remote_profile_tab(ui, tab, status_message),
    }
}

fn render_terminal_tab(
    ui: &mut Ui<'_>,
    tab: &mut WorkspaceTab,
    waker: Waker,
    status_message: &mut String,
) {
    let mut do_send = false;
    let mut do_ctrl_c = false;
    let mut do_clear = false;
    let mut do_restart = false;

    if let TabKind::LocalTerminal {
        session,
        command_input,
        ..
    } = &mut tab.kind
    {
        let snap = session.snapshot();
        ui.column().fill().p(10).gap(8).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.badge("LOCAL PTY").tone(Tone::Success);
                ui.text(format!("Shell: {}", session.shell()))
                    .mono()
                    .text_sm()
                    .muted();
                ui.text(format!("{}x{}", snap.cols, snap.rows))
                    .mono()
                    .text_sm()
                    .muted();
                if snap.alive {
                    ui.badge("Running").tone(Tone::Success);
                } else {
                    let msg = snap.exit_status.as_deref().unwrap_or("Exited");
                    ui.badge(format!("Exited ({msg})")).tone(Tone::Danger);
                }
                ui.spacer();
                if ui.button("Ctrl+C").outline().small().clicked() {
                    do_ctrl_c = true;
                }
                if ui.button("Clear").outline().small().clicked() {
                    do_clear = true;
                }
                if ui.button("Restart").outline().small().clicked() {
                    do_restart = true;
                }
            });

            let term_bg = Color::hex(0x0f1419);
            let term_fg = Color::hex(0xe6edf3);
            ui.scroll()
                .fill()
                .stick_to_end()
                .p(12)
                .rounded_md()
                .bg(term_bg)
                .bordered()
                .children(|ui| {
                    ui.column().w_fill().gap(1).children(|ui| {
                        let visible_end = snap
                            .lines
                            .iter()
                            .rposition(|line| !line.trim().is_empty())
                            .map(|idx| idx + 1)
                            .unwrap_or(1)
                            .max((snap.cursor_row as usize) + 1)
                            .min(snap.lines.len());
                        for (row_idx, line) in snap.lines[..visible_end].iter().enumerate() {
                            ui.key(row_idx, |ui| {
                                let display = if line.is_empty() { " " } else { line.as_str() };
                                ui.text(display)
                                    .mono()
                                    .text_sm()
                                    .text_color(term_fg)
                                    .selectable();
                            });
                        }
                    });
                });

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("$").mono().font_bold();
                let submitted = ui
                    .text_input(command_input)
                    .placeholder("Type shell command and press Enter...")
                    .aria_label("Terminal Command")
                    .w_fill()
                    .submitted();
                if submitted || ui.button("Send").primary().small().clicked() {
                    do_send = true;
                }
            });
        });

        if do_clear {
            session.clear_screen();
            *status_message = "Cleared terminal screen".to_string();
        }
    }

    if do_send && let Err(err) = tab.send_terminal_command() {
        *status_message = format!("Write failed: {err}");
    }
    if do_ctrl_c && let Err(err) = tab.send_interrupt() {
        *status_message = format!("Ctrl+C failed: {err}");
    }
    if do_restart {
        let wake = Arc::new(move || waker.wake());
        match tab.restart_terminal(Some(wake)) {
            Ok(()) => *status_message = "Restarted local terminal".to_string(),
            Err(err) => *status_message = format!("Restart failed: {err}"),
        }
    }
}

fn render_local_files_tab(ui: &mut Ui<'_>, tab: &mut WorkspaceTab, status_message: &mut String) {
    let mut nav_target: Option<String> = None;
    let mut preview_entry = None;

    if let TabKind::LocalFiles {
        current_path,
        entries,
        selected_preview,
        last_error,
        ..
    } = &tab.kind
    {
        ui.column().fill().p(12).gap(8).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.badge("LOCAL FS").tone(Tone::Accent);
                ui.text(current_path).mono().text_sm().truncate();
                ui.spacer();
                if ui.button("Up").outline().small().clicked()
                    && let Some(parent) = LocalFs::parent_path(current_path)
                {
                    nav_target = Some(parent);
                }
                if ui.button("Refresh").outline().small().clicked() {
                    nav_target = Some(current_path.clone());
                }
            });

            if let Some(err) = last_error {
                ui.alert(err).danger();
            }

            ui.scroll()
                .fill()
                .bordered()
                .rounded_md()
                .p(8)
                .children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        if entries.is_empty() {
                            ui.text("(empty directory)").text_sm().muted();
                        }
                        for entry in entries {
                            ui.key(&entry.path, |ui| {
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(4)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.badge(entry.kind.label()).tone(
                                            if entry.kind.is_container() {
                                                Tone::Accent
                                            } else {
                                                Tone::Neutral
                                            },
                                        );
                                        let action_label = if entry.kind.is_container() {
                                            format!("{}/", entry.name)
                                        } else {
                                            entry.name.clone()
                                        };
                                        if ui.button(&action_label).ghost().small().clicked() {
                                            if entry.kind.is_container() {
                                                nav_target = Some(entry.path.clone());
                                            } else {
                                                preview_entry = Some(entry.clone());
                                            }
                                        }
                                        ui.spacer();
                                        if !entry.kind.is_container() {
                                            ui.text(format_bytes(entry.size))
                                                .mono()
                                                .text_sm()
                                                .muted();
                                        }
                                    });
                            });
                        }
                    });
                });

            if let Some(preview) = selected_preview {
                ui.column()
                    .w_fill()
                    .h(180)
                    .p(8)
                    .gap(4)
                    .rounded_md()
                    .bordered()
                    .bg_surface()
                    .children(|ui| {
                        ui.row().w_fill().items_center().children(|ui| {
                            ui.text(&preview.path)
                                .mono()
                                .text_sm()
                                .font_medium()
                                .truncate();
                            ui.spacer();
                            ui.text(format_bytes(preview.size)).mono().text_sm().muted();
                        });
                        ui.scroll().fill().children(|ui| {
                            ui.text(&preview.body).mono().text_sm().selectable();
                        });
                    });
            }
        });
    }

    if let Some(path) = nav_target {
        *status_message = format!("Listed {path}");
        tab.navigate_local_dir(path);
    }
    if let Some(entry) = preview_entry {
        *status_message = format!("Previewing {}", entry.name);
        tab.preview_local_file(&entry);
    }
}

fn render_remote_profile_tab(ui: &mut Ui<'_>, tab: &mut WorkspaceTab, status_message: &mut String) {
    let mut trigger_probe = false;

    if let TabKind::RemoteProfile {
        profile,
        probe_report,
        last_error,
    } = &tab.kind
    {
        let desc = describe_protocol(profile.kind());
        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(20).gap(12).children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.badge(profile.kind().short_label())
                        .tone(protocol_tone(profile.kind()));
                    ui.heading(&profile.name);
                    ui.spacer();
                    if ui.button("Probe Endpoint").primary().small().clicked() {
                        trigger_probe = true;
                    }
                });

                ui.column()
                    .w_fill()
                    .p(12)
                    .gap(6)
                    .rounded_md()
                    .bordered()
                    .bg_surface()
                    .children(|ui| {
                        ui.text(format!("Endpoint: {}", profile.endpoint_summary()))
                            .mono()
                            .selectable();
                        if let Some((host, port)) = profile.config.tcp_target() {
                            ui.text(format!("TCP Target: {host}:{port}"))
                                .mono()
                                .text_sm()
                                .muted();
                        }
                        if let Some(group) = &profile.group {
                            ui.text(format!("Group: {group}")).text_sm().muted();
                        }
                        if !profile.notes.is_empty() {
                            ui.text(format!("Notes: {}", profile.notes))
                                .text_sm()
                                .muted();
                        }
                    });

                if let Some(report) = probe_report {
                    if report.reachable {
                        ui.alert(&report.detail).success();
                    } else {
                        ui.alert(&report.detail).danger();
                    }
                }
                if let Some(err) = last_error {
                    ui.alert(err).danger();
                }

                if let BackendStatus::Planned {
                    planned_crate,
                    summary,
                } = desc.status
                {
                    ui.alert(format!(
                        "Transport status: {summary}. Planned backend crate: {planned_crate}."
                    ))
                    .warning();
                }
            });
        });
    }

    if trigger_probe {
        tab.run_probe();
        if let TabKind::RemoteProfile {
            probe_report: Some(report),
            ..
        } = &tab.kind
        {
            *status_message = report.detail.clone();
        } else if let TabKind::RemoteProfile {
            last_error: Some(err),
            ..
        } = &tab.kind
        {
            *status_message = err.clone();
        }
    }
}

const fn protocol_tone(kind: ProtocolKind) -> Tone {
    match kind {
        ProtocolKind::LocalTerminal => Tone::Success,
        ProtocolKind::Ssh => Tone::Accent,
        ProtocolKind::Sftp => Tone::Warning,
        ProtocolKind::Smb => Tone::Neutral,
        ProtocolKind::S3 => Tone::Danger,
    }
}

/// Default desktop window options for `rtermx`.
pub fn window_options() -> Options {
    Options::new("rtermx")
        .size(1200.0, 760.0)
        .min_size(860.0, 560.0)
        .centered()
        .appearance(Appearance::Dark)
}
