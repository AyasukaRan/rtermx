use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use cpui_test::{Harness, Role, Setup};
use rtermx_app::{ProtocolFilter, RtermxApp, TabKind};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, ProtocolKind,
    ShellSession, SshConfig,
};

fn test_harness(store: ProfileStore) -> Harness<RtermxApp> {
    Harness::with(Setup::default().size(1280.0, 800.0), RtermxApp::new(store))
}

#[test]
fn welcome_screen_theme_toggle_and_sidebar_filters() {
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

    let mut harness = test_harness(store);
    assert!(harness.app.is_dark_mode());
    assert!(
        harness
            .find(Role::Button, "Launch Local Terminal")
            .is_some()
    );
    assert!(harness.find(Role::Button, "Open Prod Bastion").is_some());

    // Toggle theme Dark -> Light -> Dark
    harness.click(Role::Button, "Light");
    assert!(!harness.app.is_dark_mode());
    harness.click(Role::Button, "Dark");
    assert!(harness.app.is_dark_mode());

    // Filter sidebar to SSH only
    harness.click(Role::Button, "SSH");
    assert_eq!(
        harness.app.filter(),
        ProtocolFilter::Only(ProtocolKind::Ssh)
    );
    assert!(harness.find(Role::Button, "Open Prod Bastion").is_some());
    assert!(harness.find(Role::Button, "Open Local Shell").is_none());

    // Filter sidebar back to All
    harness.click(Role::Button, "All");
    assert_eq!(harness.app.filter(), ProtocolFilter::All);
    assert!(harness.find(Role::Button, "Open Local Shell").is_some());

    // Delete SSH profile from sidebar
    harness.click(Role::Button, "Delete Prod Bastion");
    assert_eq!(harness.app.store().len(), 1);
    assert!(harness.find(Role::Button, "Open Prod Bastion").is_none());
}

#[test]
fn new_profile_dialog_validates_and_saves_ssh_profile() {
    let mut harness = test_harness(ProfileStore::with_starter_profiles());
    assert_eq!(harness.app.store().len(), 1);

    harness.click(Role::Button, "New Profile");
    harness.settle();

    // Submitting with empty host should fail validation and keep profile count at 1.
    harness.click(Role::Button, "Save Profile");
    assert_eq!(harness.app.store().len(), 1);

    // Fill in profile name and host.
    harness.click(Role::TextInput, "Profile Name");
    harness.type_text("Staging Server");
    harness.click(Role::TextInput, "Host");
    harness.type_text("192.168.10.25");

    harness.click(Role::Button, "Save Profile");
    harness.settle();

    assert_eq!(harness.app.store().len(), 2);
    let saved = harness
        .app
        .store()
        .profiles()
        .iter()
        .find(|p| p.name == "Staging Server")
        .expect("new SSH profile should be saved");
    assert_eq!(saved.kind(), ProtocolKind::Ssh);
    assert!(saved.endpoint_summary().contains("192.168.10.25:22"));
}

#[test]
fn quick_connect_uri_opens_s3_tab_and_rejects_invalid_uri() {
    let mut harness = test_harness(ProfileStore::with_starter_profiles());

    // Invalid URI reports error and opens no tabs.
    harness.click(Role::TextInput, "Quick Connect URI");
    harness.type_text("ftp://unsupported.example.com");
    harness.click(Role::Button, "Connect");
    assert!(harness.app.tabs().is_empty());
    assert!(
        harness
            .app
            .status_message()
            .contains("unsupported protocol")
    );

    // Clear and enter a valid S3 URI (select all or replace via fresh harness for determinism).
    let mut harness = test_harness(ProfileStore::with_starter_profiles());
    harness.click(Role::TextInput, "Quick Connect URI");
    harness.type_text("s3://rtermx-backups/daily?region=ap-east-1");
    harness.click(Role::Button, "Connect");

    assert_eq!(harness.app.tabs().len(), 1);
    let tab = harness.app.active_tab().expect("active S3 tab");
    assert_eq!(tab.protocol(), ProtocolKind::S3);
    assert!(harness.find(Role::Button, "Probe Endpoint").is_some());

    // Close the tab.
    let close_name = format!("Close {}", tab.title);
    harness.click(Role::Button, &close_name);
    assert!(harness.app.tabs().is_empty());
}

#[test]
fn live_local_terminal_tab_runs_command_end_to_end() {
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

    let mut harness = test_harness(store);
    harness.click(Role::Button, "Open Test Shell");
    assert_eq!(harness.app.tabs().len(), 1);

    harness.click(Role::TextInput, "Terminal Command");
    harness.type_text("echo RTERMX_UI_E2E_PASS");
    harness.click(Role::Button, "Send");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        harness.advance(Duration::from_millis(50));
        if let Some(tab) = harness.app.active_tab()
            && let TabKind::LocalTerminal { session, .. } = &tab.kind
        {
            let snap = session.snapshot();
            if snap
                .lines
                .iter()
                .any(|line| line.contains("RTERMX_UI_E2E_PASS"))
            {
                found = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(found, "expected PTY command output in LocalTerminal tab");

    harness.click(Role::Button, "Clear");
    harness.click(Role::Button, "Close Test Shell");
    assert!(harness.app.tabs().is_empty());
}

#[test]
fn remote_profile_probe_detects_local_tcp_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut store = ProfileStore::new_in_memory();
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

    let mut harness = test_harness(store);
    harness.click(Role::Button, "Open Probe Target");
    harness.click(Role::Button, "Probe Endpoint");

    assert!(
        harness.app.status_message().contains("TCP reachable"),
        "unexpected status message: {}",
        harness.app.status_message()
    );
    drop(listener);
}

#[test]
fn local_files_tab_opens_navigates_and_previews_file() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("rtermx-ui-files-{}-{nanos}", std::process::id()));
    let subdir = root.join("configs");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(subdir.join("hello.txt"), "rtermx file preview body").unwrap();

    let mut app = RtermxApp::new(ProfileStore::with_starter_profiles());
    app.open_local_files_tab(rtermx_protocols::LocalFs::new(&root));
    let mut harness = Harness::with(Setup::default().size(1280.0, 800.0), app);

    assert_eq!(harness.app.tabs().len(), 1);
    assert!(harness.find(Role::Button, "Refresh").is_some());
    assert!(harness.find(Role::Button, "Up").is_some());

    // Enter subdirectory and preview text file
    harness.click(Role::Button, "configs/");
    assert!(harness.find(Role::Button, "hello.txt").is_some());
    harness.click(Role::Button, "hello.txt");
    assert!(
        harness
            .app
            .status_message()
            .contains("Previewing hello.txt")
    );
    if let Some(tab) = harness.app.active_tab()
        && let TabKind::LocalFiles {
            selected_preview: Some(preview),
            ..
        } = &tab.kind
    {
        assert_eq!(preview.body, "rtermx file preview body");
    } else {
        panic!("expected file preview to be populated");
    }

    // Navigate back up
    harness.click(Role::Button, "Up");
    assert!(harness.find(Role::Button, "configs/").is_some());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn new_profile_dialog_creates_s3_and_smb_profiles() {
    let mut harness = test_harness(ProfileStore::new_in_memory());

    // Create an S3 profile via sidebar filter + New Profile dialog
    harness.click(Role::Button, "S3");
    harness.click(Role::Button, "New Profile");
    harness.settle();

    harness.click(Role::TextInput, "Profile Name");
    harness.type_text("MinIO Archive");
    harness.click(Role::TextInput, "S3 Bucket");
    harness.type_text("prod-logs");
    harness.click(Role::TextInput, "S3 Endpoint");
    harness.type_text("https://minio.internal:9000");
    harness.click(Role::Button, "Save Profile");
    harness.settle();

    assert_eq!(harness.app.store().len(), 1);
    assert_eq!(harness.app.store().profiles()[0].kind(), ProtocolKind::S3);

    // Create an SMB profile
    harness.click(Role::Button, "SMB");
    harness.click(Role::Button, "New Profile");
    harness.settle();

    harness.click(Role::TextInput, "Host");
    harness.type_text("nas.internal");
    harness.click(Role::TextInput, "SMB Share");
    harness.type_text("engineering");
    harness.click(Role::Button, "Save Profile");
    harness.settle();

    assert_eq!(harness.app.store().len(), 2);
    let smb = &harness.app.store().profiles()[1];
    assert_eq!(smb.kind(), ProtocolKind::Smb);
    assert!(smb.endpoint_summary().contains("smb://"));
    assert!(
        smb.endpoint_summary()
            .contains("nas.internal:445/engineering")
    );
}
