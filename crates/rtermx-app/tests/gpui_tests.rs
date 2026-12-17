use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{Focusable, Modifiers, TestAppContext, px, size};
use rtermx_app::{
    FocusedTarget, ProtocolFilter, RtermxApp, TabKind, parent_path_for_protocol,
    resolve_terminal_font_family, split_line_at_display_col,
};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LaunchSpec, LocalTerminalConfig, ProfileStore,
    ProtocolError, ProtocolKind, S3Config, SettingsStore, ShellSession, SshConfig, TerminalTarget,
};
use rtermx_desktop::TerminalLauncher;
use rtermx_plugins::{
    PluginArtifact, PluginDownloader, PluginError, PluginInstallStatus, PluginManager,
    compute_sha256_hex, current_target_triple,
};
use rtermx_protocols::LocalFs;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rtermx-gpui-test-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<LaunchSpec>>,
}

impl RecordingLauncher {
    fn specs(&self) -> Vec<LaunchSpec> {
        self.launched.lock().unwrap().clone()
    }
}

impl TerminalLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<(), ProtocolError> {
        self.launched.lock().unwrap().push(spec.clone());
        Ok(())
    }
}

struct MockDownloader {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MockDownloader {
    fn new(entries: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self {
            files: Mutex::new(entries.into_iter().collect()),
        }
    }
}

impl PluginDownloader for MockDownloader {
    fn download(&self, url: &str) -> Result<Vec<u8>, PluginError> {
        self.files
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| PluginError::DownloadFailed {
                url: url.to_string(),
                detail: "not found in mock downloader".to_string(),
            })
    }
}

#[gpui::test]
fn gpui_window_renders_theme_filters_and_profile_crud(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "ssh-bastion",
            "Prod Bastion",
            ConnectionConfig::Ssh(SshConfig {
                host: "10.0.0.10".into(),
                port: 22,
                username: "ops".into(),
                ..SshConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RtermxApp::new(store, cx));
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        assert!(app.is_dark_mode());
        app.toggle_theme();
        assert!(!app.is_dark_mode());
        app.toggle_theme();
        assert!(app.is_dark_mode());

        app.set_filter(ProtocolFilter::Only(ProtocolKind::Ssh));
        assert_eq!(app.filter(), ProtocolFilter::Only(ProtocolKind::Ssh));

        // Open modal, reject empty host, then save valid SSH profile.
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        assert!(app.is_new_profile_modal_open());
        assert!(!app.save_new_profile());
        assert_eq!(app.store().len(), 2);

        app.draft_mut().name = "Staging API".into();
        app.draft_mut().host = "192.168.10.25".into();
        assert!(app.save_new_profile());
        assert!(!app.is_new_profile_modal_open());
        assert_eq!(app.store().len(), 3);

        app.delete_profile("ssh-bastion");
        assert_eq!(app.store().len(), 2);
        cx.notify();
    });
    visual_cx.run_until_parked();
}

#[gpui::test]
fn custom_terminal_ghostty_default_and_ssh_uri_handoff(cx: &mut TestAppContext) {
    let temp = unique_temp_dir("terminals");
    let launcher = Arc::new(RecordingLauncher::default());
    let launcher_trait: Arc<dyn TerminalLauncher> = launcher.clone();
    let plugin_manager = Arc::new(Mutex::new(PluginManager::new(
        temp.join("plugins"),
        temp.join("plugins.toml"),
    )));
    let downloader: Arc<dyn PluginDownloader> = Arc::new(MockDownloader::new([]));

    let (view, visual_cx) = cx.add_window_view(|_window, cx| {
        RtermxApp::with_dependencies(
            ProfileStore::with_starter_profiles(),
            SettingsStore::new_in_memory(),
            plugin_manager,
            launcher_trait,
            downloader,
            cx,
        )
    });
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        app.open_terminals_manager_tab();
        assert!(matches!(
            app.active_tab().map(|t| &t.kind),
            Some(TabKind::TerminalsManager)
        ));

        // Create a custom Ghostty terminal definition and set it as default.
        app.custom_term_draft_mut().id = "ghostty-custom".into();
        app.custom_term_draft_mut().name = "Ghostty Custom".into();
        app.custom_term_draft_mut().program =
            "/Applications/Ghostty.app/Contents/MacOS/ghostty".into();
        app.custom_term_draft_mut().working_dir_args = "--working-directory={cwd}".into();
        app.custom_term_draft_mut().exec_args = "-e".into();
        assert!(app.save_custom_terminal_draft());

        app.set_default_terminal(TerminalTarget::external("ghostty-custom"));

        // Opening a local profile now launches in our custom Ghostty instead of opening an embedded tab.
        let local = ConnectionProfile::new(
            "local-work",
            "Work",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                working_dir: Some(PathBuf::from("/tmp")),
                ..LocalTerminalConfig::default()
            }),
        );
        app.open_profile(local);

        // Quick URI with `?terminal=ghostty-custom` hands off SSH directly to Ghostty!
        app.set_quick_uri("ssh://ops@10.0.1.9:2222?terminal=ghostty-custom");
        app.open_quick_uri();
        cx.notify();
    });
    visual_cx.run_until_parked();

    let specs = launcher.specs();
    assert_eq!(specs.len(), 2);
    assert_eq!(
        specs[0].program,
        "/Applications/Ghostty.app/Contents/MacOS/ghostty"
    );
    assert!(
        specs[0]
            .args
            .contains(&"--working-directory=/tmp".to_string())
    );
    assert_eq!(
        specs[1].program,
        "/Applications/Ghostty.app/Contents/MacOS/ghostty"
    );
    assert!(specs[1].args.contains(&"ssh".to_string()));
    assert!(specs[1].args.contains(&"ops@10.0.1.9".to_string()));

    let _ = fs::remove_dir_all(&temp);
}

#[gpui::test]
fn gpui_plugin_manager_handles_on_demand_s3_plugin_lifecycle(cx: &mut TestAppContext) {
    let temp = unique_temp_dir("plugins");
    let payload = b"#!/bin/sh\necho mock-s3-plugin\n".to_vec();
    let sha = compute_sha256_hex(&payload);
    let url = "https://example.invalid/rtermx-plugin-s3".to_string();
    let target = current_target_triple();

    let mut mgr = PluginManager::new(temp.join("plugins"), temp.join("plugins.toml"));
    let entry = mgr
        .catalog_mut()
        .plugins
        .iter_mut()
        .find(|p| p.id == "rtermx-plugin-s3")
        .unwrap();
    entry.artifacts.insert(
        target,
        PluginArtifact {
            url: url.clone(),
            sha256: sha,
            entrypoint: "rtermx-plugin-s3".into(),
            size_kb: 1,
        },
    );

    let plugin_manager = Arc::new(Mutex::new(mgr));
    let launcher: Arc<dyn TerminalLauncher> = Arc::new(RecordingLauncher::default());
    let downloader: Arc<dyn PluginDownloader> = Arc::new(MockDownloader::new([(url, payload)]));

    let (view, visual_cx) = cx.add_window_view(|_window, cx| {
        RtermxApp::with_dependencies(
            ProfileStore::with_starter_profiles(),
            SettingsStore::new_in_memory(),
            plugin_manager,
            launcher,
            downloader,
            cx,
        )
    });
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        // Opening S3 before installing plugin shows PluginRequired guidance.
        app.set_quick_uri("s3://rtermx-backups/daily?region=ap-east-1");
        app.open_quick_uri();
        assert_eq!(app.tabs().len(), 1);
        match &app.active_tab().unwrap().kind {
            TabKind::RemoteProfile {
                plugin_required_id, ..
            } => {
                assert_eq!(plugin_required_id.as_deref(), Some("rtermx-plugin-s3"));
            }
            _ => panic!("expected RemoteProfile tab prompting for S3 plugin"),
        }

        // Open Plugin Manager and install S3 plugin on demand.
        app.open_plugins_manager_tab();
        app.install_catalog_plugin("rtermx-plugin-s3");
        assert!(app.status_message().contains("SHA-256 verified"));

        {
            let guard = app.plugin_manager().lock().unwrap();
            assert_eq!(
                guard.get_installed("rtermx-plugin-s3").unwrap().status,
                PluginInstallStatus::InstalledEnabled
            );
        }

        app.set_plugin_enabled("rtermx-plugin-s3", false);
        {
            let guard = app.plugin_manager().lock().unwrap();
            assert_eq!(
                guard.get_installed("rtermx-plugin-s3").unwrap().status,
                PluginInstallStatus::InstalledDisabled
            );
        }

        app.uninstall_plugin("rtermx-plugin-s3");
        {
            let guard = app.plugin_manager().lock().unwrap();
            assert!(guard.get_installed("rtermx-plugin-s3").is_none());
        }
        cx.notify();
    });
    visual_cx.run_until_parked();

    let _ = fs::remove_dir_all(&temp);
}

#[gpui::test]
fn embedded_terminal_local_files_and_tcp_probe_work_end_to_end(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let root = unique_temp_dir("files");
    let subdir = root.join("configs");
    fs::create_dir_all(&subdir).unwrap();
    fs::write(subdir.join("hello.txt"), "rtermx gpui preview body").unwrap();

    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-sh",
            "Test Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "ssh-probe",
            "Probe Target",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                port,
                username: "tester".into(),
                ..SshConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RtermxApp::new(store, cx));
    visual_cx.run_until_parked();

    // 1. Embedded Local Terminal executes a real command via PTY.
    view.update(visual_cx, |app, cx| {
        let local = app.store().get("local-sh").unwrap().clone();
        app.open_profile(local);
        app.send_active_terminal_command(Some("echo RTERMX_GPUI_E2E_PASS".into()));
        cx.notify();
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.contains("RTERMX_GPUI_E2E_PASS"));
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(found, "expected PTY output in GPUI LocalTerminal tab");

    // 2. Local File Browser navigates directory & previews file.
    view.update(visual_cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(&root));
        let tab = app.active_tab_mut().unwrap();
        tab.navigate_dir(subdir.display().to_string()).unwrap();
        let file_entry = match &tab.kind {
            TabKind::FileBrowser { entries, .. } => entries
                .iter()
                .find(|e| e.name == "hello.txt")
                .cloned()
                .expect("hello.txt should be listed"),
            _ => panic!("expected FileBrowser tab"),
        };
        tab.preview_file(&file_entry).unwrap();
        match &tab.kind {
            TabKind::FileBrowser {
                selected_preview: Some(preview),
                ..
            } => assert_eq!(preview.body, "rtermx gpui preview body"),
            _ => panic!("expected file preview"),
        }

        // 3. Remote TCP probe detects local listener.
        let ssh = app.store().get("ssh-probe").unwrap().clone();
        app.open_profile(ssh);
        app.run_active_probe();
        assert!(
            app.status_message().contains("TCP reachable"),
            "unexpected status: {}",
            app.status_message()
        );
        cx.notify();
    });
    visual_cx.run_until_parked();

    drop(listener);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn gpui_keystrokes_drive_inputs_modal_escape_and_direct_pty_typing(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-keys",
            "Key Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RtermxApp::new(store, cx));
    visual_cx.run_until_parked();

    // 1. Focus root, open New Profile modal, press Escape -> closes modal.
    visual_cx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        view.update(cx, |app, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            cx.notify();
        });
    });
    visual_cx.run_until_parked();
    assert!(view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    visual_cx.simulate_keystrokes("escape");
    visual_cx.run_until_parked();
    assert!(!view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    // 2. Focus QuickUri and type invalid URI via real GPUI keystrokes + Enter.
    view.update(visual_cx, |app, cx| {
        app.set_focused_target(FocusedTarget::QuickUri);
        cx.notify();
    });
    visual_cx.simulate_keystrokes("b a d enter");
    visual_cx.run_until_parked();
    assert!(view.read_with(visual_cx, |app, _| {
        app.status_message().contains("expected '<scheme>://...'")
    }));

    // 3. Open live embedded terminal and type a command directly via GPUI keystrokes into PTY!
    view.update(visual_cx, |app, cx| {
        let profile = app.store().get("local-keys").unwrap().clone();
        app.open_profile(profile);
        assert_eq!(app.focused_target(), FocusedTarget::TerminalViewport);
        cx.notify();
    });
    visual_cx.run_until_parked();

    visual_cx.simulate_keystrokes("e c h o space K E Y _ O K enter");
    visual_cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.contains("KEY_OK"));
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(found, "expected direct GPUI keystrokes to execute in PTY");
}

#[gpui::test]
fn gpui_layout_bounds_custom_terminal_modal_and_click_focus_work(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-click",
            "Click Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RtermxApp::new(store, cx));
    visual_cx.simulate_resize(size(px(1260.0), px(780.0)));
    visual_cx.run_until_parked();

    // 1. Verify sidebar-search-input does NOT stretch vertically (regression for `.flex_1()` in flex_col).
    let search_bounds = visual_cx
        .debug_bounds("sidebar-search-input")
        .expect("sidebar-search-input bounds");
    let list_bounds = visual_cx
        .debug_bounds("sidebar-profile-list")
        .expect("sidebar-profile-list bounds");
    let search_h = f32::from(search_bounds.size.height);
    let list_h = f32::from(list_bounds.size.height);
    assert!(
        (16.0..=60.0).contains(&search_h),
        "sidebar search input should be single-line height, got {search_h}px"
    );
    assert!(
        list_h > 300.0,
        "sidebar profile list should receive remaining height, got {list_h}px"
    );

    // 2. Add a custom terminal, open New Profile modal, and verify:
    //    (a) custom terminal IS visible/selectable (regression for `.take(4)` hiding custom terminals)
    //    (b) single-column inputs inside modal have proper non-collapsed single-line heights
    //    (c) Tab cycles form focus cleanly and clicking backdrop closes the modal.
    view.update(visual_cx, |app, cx| {
        app.custom_term_draft_mut().id = "ghostty-nightly".into();
        app.custom_term_draft_mut().name = "Ghostty Nightly".into();
        app.custom_term_draft_mut().program = "ghostty".into();
        assert!(app.save_custom_terminal_draft());
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        cx.notify();
    });
    visual_cx.run_until_parked();

    let custom_term_btn = visual_cx
        .debug_bounds("modal-term-ghostty-nightly")
        .expect("custom terminal must appear in New Profile modal");
    assert!(f32::from(custom_term_btn.size.width) > 20.0);

    for selector in [
        "modal-profile-name",
        "modal-profile-group",
        "modal-username",
        "modal-key-path",
        "modal-jump-host",
    ] {
        let bounds = visual_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing bounds for {selector}"));
        let h = f32::from(bounds.size.height);
        assert!(
            (16.0..=60.0).contains(&h),
            "modal input '{selector}' should have single-line height, got {h}px"
        );
    }

    // Focus modal via clicking modal-profile-name, then press Tab -> moves to ProfileGroup.
    let name_bounds = visual_cx.debug_bounds("modal-profile-name").unwrap();
    visual_cx.simulate_click(name_bounds.center(), Modifiers::none());
    visual_cx.run_until_parked();
    assert_eq!(
        view.read_with(visual_cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileName
    );
    visual_cx.simulate_keystrokes("tab");
    visual_cx.run_until_parked();
    assert_eq!(
        view.read_with(visual_cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileGroup
    );

    // Clicking the modal backdrop closes the modal cleanly without clicking buttons underneath.
    let backdrop_bounds = visual_cx
        .debug_bounds("new-profile-modal-backdrop")
        .unwrap();
    let corner_click = gpui::point(
        backdrop_bounds.origin.x + px(12.0),
        backdrop_bounds.origin.y + px(12.0),
    );
    visual_cx.simulate_click(corner_click, Modifiers::none());
    visual_cx.run_until_parked();
    assert!(!view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    // 3. Click the sidebar "Open" button WITHOUT any manual window.focus() call in the test,
    //    then immediately type keystrokes and verify the PTY executes them AND resizes dynamically!
    let open_btn = visual_cx
        .debug_bounds("open-local-click")
        .expect("open-local-click button bounds");
    visual_cx.simulate_click(open_btn.center(), Modifiers::none());
    visual_cx.run_until_parked();

    visual_cx.simulate_keystrokes("e c h o space C L I C K _ F O C U S _ O K enter");
    visual_cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.contains("CLICK_FOCUS_OK"));
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        found,
        "clicking sidebar Open button must focus window so direct PTY typing works immediately"
    );

    // Resizing window dynamically resizes the embedded PTY grid.
    let initial_cols = view.read_with(visual_cx, |app, _| match &app.active_tab().unwrap().kind {
        TabKind::LocalTerminal { session, .. } => session.snapshot().cols,
        _ => panic!("expected LocalTerminal"),
    });
    visual_cx.simulate_resize(size(px(820.0), px(520.0)));
    visual_cx.run_until_parked();
    let smaller_cols = view.read_with(visual_cx, |app, _| match &app.active_tab().unwrap().kind {
        TabKind::LocalTerminal { session, .. } => session.snapshot().cols,
        _ => panic!("expected LocalTerminal"),
    });
    assert!(
        smaller_cols < initial_cols,
        "expected PTY cols to shrink on window resize ({initial_cols} -> {smaller_cols})"
    );
}

#[gpui::test]
fn plugin_catalog_url_refresh_in_place_retry_and_protocol_parent_paths(cx: &mut TestAppContext) {
    // 1. Verify protocol-aware parent paths for S3, SFTP, and SMB.
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::S3, "logs/2026", ""),
        Some("logs".to_string())
    );
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::S3, "logs", ""),
        Some(String::new())
    );
    assert_eq!(parent_path_for_protocol(ProtocolKind::S3, "", ""), None);
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::Sftp, "/var/www", "/"),
        Some("/var".to_string())
    );
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::Sftp, "/var", "/"),
        Some("/".to_string())
    );
    assert_eq!(parent_path_for_protocol(ProtocolKind::Sftp, "/", "/"), None);

    // 2. Verify catalog URL refresh + in-place retry upgrading RemoteProfile -> FileBrowser
    //    without duplicating tabs!
    let temp = unique_temp_dir("inplace-retry");
    let target = current_target_triple();
    let payload = br#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"handshake"'*)
      echo '{"id":1,"result":{"plugin_id":"rtermx-plugin-s3","version":"0.1.0","api_version":1,"protocols":["s3"],"capabilities":["remote_fs"]}}'
      ;;
    *'"fs.connect"'*)
      echo '{"id":2,"result":{"session_id":"sess-1","protocol":"s3","root_path":""}}'
      ;;
    *'"fs.list_dir"'*)
      echo '{"id":3,"result":{"entries":[{"name":"readme.txt","path":"readme.txt","kind":"file","size":5}]}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
    *)
      echo '{"id":99,"result":{"ok":true}}'
      ;;
  esac
done
"#
    .to_vec();
    let sha = compute_sha256_hex(&payload);
    let bin_url = "https://example.invalid/s3.bin".to_string();
    let cat_url = "https://example.invalid/catalog.toml".to_string();

    let mut cat = rtermx_plugins::default_official_catalog();
    cat.plugins
        .iter_mut()
        .find(|p| p.id == "rtermx-plugin-s3")
        .unwrap()
        .artifacts
        .insert(
            target,
            PluginArtifact {
                url: bin_url.clone(),
                sha256: sha,
                entrypoint: "rtermx-plugin-s3".into(),
                size_kb: 1,
            },
        );
    let cat_bytes = cat.to_toml_string().unwrap().into_bytes();

    let plugin_manager = Arc::new(Mutex::new(PluginManager::new(
        temp.join("plugins"),
        temp.join("plugins.toml"),
    )));
    let launcher: Arc<dyn TerminalLauncher> = Arc::new(RecordingLauncher::default());
    let downloader: Arc<dyn PluginDownloader> = Arc::new(MockDownloader::new([
        (cat_url.clone(), cat_bytes),
        (bin_url, payload),
    ]));

    let (view, visual_cx) = cx.add_window_view(|_window, cx| {
        RtermxApp::with_dependencies(
            ProfileStore::with_starter_profiles(),
            SettingsStore::new_in_memory(),
            plugin_manager,
            launcher,
            downloader,
            cx,
        )
    });
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        app.set_quick_uri("s3://demo-bucket/logs?region=us-east-1");
        app.open_quick_uri();
        assert_eq!(app.tabs().len(), 1);

        // Retry before plugin install updates tab in place (does NOT open duplicate tab).
        assert!(!app.retry_active_remote_profile());
        assert_eq!(app.tabs().len(), 1);

        // Refresh catalog via URL and install plugin on demand.
        assert!(app.refresh_plugin_catalog_from_url(&cat_url));
        assert!(app.install_catalog_plugin("rtermx-plugin-s3"));
        assert!(app.status_message().contains("SHA-256 verified"));

        // On Unix where `/bin/sh` runs our test plugin script, retrying upgrades the RemoteProfile
        // tab IN PLACE into a live FileBrowser tab (tab count stays 1, no duplicate!).
        #[cfg(unix)]
        {
            assert!(app.retry_active_remote_profile());
            assert_eq!(app.tabs().len(), 1);
            match &app.active_tab().unwrap().kind {
                TabKind::FileBrowser { entries, .. } => {
                    assert_eq!(entries.len(), 1);
                    assert_eq!(entries[0].name, "readme.txt");
                }
                _ => panic!("expected RemoteProfile tab to upgrade in place into FileBrowser"),
            }
        }
        cx.notify();
    });
    visual_cx.run_until_parked();

    let _ = fs::remove_dir_all(&temp);
}

#[test]
fn terminal_font_resolution_and_unicode_cursor_splitting() {
    // 1. Generic "monospace" and missing fonts resolve to a concrete installed monospace font.
    let linux_fonts = vec![
        "Ubuntu".to_string(),
        "DejaVu Sans".to_string(),
        "Liberation Mono".to_string(),
    ];
    assert_eq!(
        resolve_terminal_font_family("monospace", &linux_fonts),
        "Liberation Mono"
    );
    assert_eq!(
        resolve_terminal_font_family("MissingFont", &linux_fonts),
        "Liberation Mono"
    );
    assert_eq!(
        resolve_terminal_font_family("Liberation Mono", &linux_fonts),
        "Liberation Mono"
    );
    // Empty font list (e.g. NoopTextSystem) preserves configured font name.
    assert_eq!(resolve_terminal_font_family("Menlo", &[]), "Menlo");

    // 2. Display-column cursor splitting handles CJK double-width glyphs, combining marks,
    //    and cursor positions beyond the trimmed end of the line.
    assert_eq!(
        split_line_at_display_col("中文光标ABCD", 8),
        ("中文光标".to_string(), "A".to_string(), "BCD".to_string())
    );
    assert_eq!(
        split_line_at_display_col("中文光标ABCD", 3),
        ("中".to_string(), "文".to_string(), "光标ABCD".to_string())
    );
    assert_eq!(
        split_line_at_display_col("a\u{0301}b", 0),
        (String::new(), "a\u{0301}".to_string(), "b".to_string())
    );
    assert_eq!(
        split_line_at_display_col("a\u{0301}b", 1),
        ("a\u{0301}".to_string(), "b".to_string(), String::new())
    );
    assert_eq!(
        split_line_at_display_col("LEFT", 10),
        ("LEFT      ".to_string(), " ".to_string(), String::new())
    );
    assert_eq!(
        split_line_at_display_col("", 0),
        (String::new(), " ".to_string(), String::new())
    );
}

#[gpui::test]
fn narrow_window_layout_keeps_actions_and_status_within_bounds(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "local-narrow",
            "Narrow Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "s3-very-long",
            "Archive Bucket S3 Very Long Production Profile Name Example",
            ConnectionConfig::S3(S3Config {
                endpoint: Some("https://minio.internal.example.com:9000".into()),
                region: "us-east-1".into(),
                bucket: "company-production-backups-2026".into(),
                prefix: "logs/rtermx/".into(),
                force_path_style: true,
                ..S3Config::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RtermxApp::new(store, cx));
    let win_w = 860.0f32;
    visual_cx.simulate_resize(size(px(win_w), px(620.0)));
    visual_cx.run_until_parked();

    let assert_within_window = |visual_cx: &mut gpui::VisualTestContext, selector: &'static str| {
        let bounds = visual_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing bounds for selector '{selector}'"));
        let right = f32::from(bounds.origin.x + bounds.size.width);
        assert!(
            right <= win_w + 1.0,
            "selector '{selector}' overflowed window width ({right:.1}px > {win_w:.1}px)"
        );
    };

    // 1. TerminalsManager preset action button stays inside 860px window.
    view.update(visual_cx, |app, cx| {
        app.open_terminals_manager_tab();
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "term-set-default-embedded");
    assert_within_window(visual_cx, "status-bar-summary");

    // 2. PluginsManager install buttons stay inside 860px window.
    view.update(visual_cx, |app, cx| {
        app.open_plugins_manager_tab();
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "plugin-install-rtermx-plugin-sftp");
    assert_within_window(visual_cx, "plugin-install-rtermx-plugin-s3");

    // 3. RemoteProfile header button & status bar summary stay inside 860px window even with long name/URI.
    view.update(visual_cx, |app, cx| {
        let p = app.store().get("s3-very-long").unwrap().clone();
        app.open_profile(p);
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "remote-probe");
    assert_within_window(visual_cx, "status-bar-summary");

    // 4. LocalTerminal header buttons (including rightmost Restart) stay inside 860px window.
    view.update(visual_cx, |app, cx| {
        let p = app.store().get("local-narrow").unwrap().clone();
        app.open_profile(p);
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "term-restart");
    assert_within_window(visual_cx, "status-bar-summary");
}
