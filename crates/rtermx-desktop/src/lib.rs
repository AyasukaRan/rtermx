//! Desktop-only OS runtime layer for `rtermx` (macOS / Linux / Windows).
//!
//! Isolates desktop-specific capabilities from the mobile-safe shared core crates:
//! - Local PTY spawning via `portable-pty` ([`LocalPtySession`], [`LocalPtyShellProvider`])
//! - Auto-detection & detached launching of custom external terminals such as **Ghostty**,
//!   WezTerm, Alacritty, Kitty, iTerm2, macOS Terminal, and Windows Terminal
//! - Out-of-process NDJSON JSON-RPC plugin execution ([`ProcessRemoteFs`],
//!   [`ProcessPluginProvider`]) and lightweight `file://` / `https://` on-demand downloading

mod external_terminal;
mod plugin_host;
mod pty;

use std::sync::{Arc, Mutex};

use rtermx_plugins::PluginManager;
use rtermx_protocols::ProtocolRegistry;

pub use external_terminal::{
    DetectedTerminal, SystemTerminalLauncher, TerminalLauncher, detect_installed_terminals,
    launch_profile_in_terminal,
};
pub use plugin_host::{DesktopPluginDownloader, ProcessPluginProvider, ProcessRemoteFs};
pub use pty::{LocalPtySession, LocalPtyShellProvider};

/// Builds a [`ProtocolRegistry`] wired with desktop Local PTY support and dynamic out-of-process
/// plugin loading (for SFTP, SMB, S3, and third-party plugins).
pub fn build_desktop_registry(plugin_manager: Arc<Mutex<PluginManager>>) -> ProtocolRegistry {
    let mut registry = ProtocolRegistry::new();
    registry.register_shell_provider(Arc::new(LocalPtyShellProvider));
    registry.register_remote_fs_provider(Arc::new(ProcessPluginProvider::new(plugin_manager)));
    registry
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use rtermx_core::{
        ConnectionConfig, ConnectionProfile, LaunchSpec, LocalTerminalConfig, ProtocolError,
        ShellSession, SshConfig, TerminalSize, TerminalSnapshot, builtin_terminal_presets_for_os,
    };
    use rtermx_plugins::PluginDownloader;
    use rtermx_terminal::WakeCallback;

    use super::*;

    fn wait_for_text(
        session: &LocalPtySession,
        needle: &str,
        timeout: Duration,
    ) -> TerminalSnapshot {
        let deadline = Instant::now() + timeout;
        loop {
            let snap = session.snapshot();
            if snap.lines.iter().any(|line| line.contains(needle)) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for '{needle}' in terminal output:\n{}",
                snap.lines.join("\n")
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn spawns_local_pty_executes_command_and_wakes_callback() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let cb: WakeCallback = Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
        });

        #[cfg(windows)]
        let cfg = LocalTerminalConfig {
            shell: Some("cmd.exe".into()),
            ..LocalTerminalConfig::default()
        };
        #[cfg(not(windows))]
        let cfg = LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            ..LocalTerminalConfig::default()
        };

        let session = LocalPtySession::spawn(&cfg, TerminalSize { cols: 80, rows: 24 }, Some(cb))
            .expect("spawn local pty");
        assert!(session.is_alive());

        session
            .write_str("echo RTERMX_PTY_MARKER_42\n")
            .expect("write command");
        let snap = wait_for_text(&session, "RTERMX_PTY_MARKER_42", Duration::from_secs(5));
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(wakes.load(Ordering::SeqCst) > 0);

        session
            .resize(TerminalSize {
                cols: 120,
                rows: 36,
            })
            .expect("resize pty");
        let resized = session.snapshot();
        assert_eq!(resized.cols, 120);
        assert_eq!(resized.rows, 36);

        session.clear_screen();
        let cleared = session.snapshot();
        assert!(
            cleared
                .lines
                .iter()
                .all(|line| !line.contains("RTERMX_PTY_MARKER_42"))
        );

        session.close().expect("close pty");
        assert!(!session.is_alive());
    }

    #[test]
    fn rejects_nonexistent_working_dir_and_missing_binary() {
        let bad_dir = LocalTerminalConfig {
            working_dir: Some(PathBuf::from("/nonexistent-rtermx-dir-xyz-999")),
            ..LocalTerminalConfig::default()
        };
        assert!(matches!(
            LocalPtySession::spawn(&bad_dir, TerminalSize::default(), None),
            Err(ProtocolError::NotFound(_))
        ));

        let bad_bin = LocalTerminalConfig {
            shell: Some("/nonexistent-rtermx-shell-binary-xyz".into()),
            ..LocalTerminalConfig::default()
        };
        assert!(matches!(
            LocalPtySession::spawn(&bad_bin, TerminalSize::default(), None),
            Err(ProtocolError::Io(_))
        ));
    }

    #[derive(Default)]
    struct RecordingLauncher {
        specs: Mutex<Vec<LaunchSpec>>,
    }

    impl TerminalLauncher for RecordingLauncher {
        fn launch(&self, spec: &LaunchSpec) -> Result<(), ProtocolError> {
            self.specs.lock().unwrap().push(spec.clone());
            Ok(())
        }
    }

    #[test]
    fn launches_local_and_ssh_profiles_in_ghostty_via_launcher_trait() {
        let launcher = RecordingLauncher::default();
        let presets = builtin_terminal_presets_for_os("macos");
        let ghostty = presets.iter().find(|t| t.id == "ghostty").unwrap();

        let local_profile = ConnectionProfile::new(
            "local-dev",
            "Dev Workspace",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                working_dir: Some(PathBuf::from("/tmp")),
                ..LocalTerminalConfig::default()
            }),
        );
        let local_spec = launch_profile_in_terminal(&local_profile, ghostty, &launcher).unwrap();
        assert_eq!(local_spec.program, "open");
        assert!(local_spec.args.contains(&"Ghostty".to_string()));
        assert!(
            local_spec
                .args
                .contains(&"--working-directory=/tmp".to_string())
        );

        let ssh_profile = ConnectionProfile::new(
            "ssh-prod",
            "Prod SSH",
            ConnectionConfig::Ssh(SshConfig {
                host: "10.0.0.10".into(),
                port: 2222,
                username: "ops".into(),
                ..SshConfig::default()
            }),
        );
        let ssh_spec = launch_profile_in_terminal(&ssh_profile, ghostty, &launcher).unwrap();
        assert!(ssh_spec.args.contains(&"ssh".to_string()));
        assert!(ssh_spec.args.contains(&"ops@10.0.0.10".to_string()));
        assert_eq!(launcher.specs.lock().unwrap().len(), 2);
    }

    #[test]
    fn desktop_downloader_rejects_insecure_http_urls() {
        let dl = DesktopPluginDownloader;
        assert!(dl.download("http://example.com/plugin").is_err());
        assert!(dl.download("ftp://example.com/plugin").is_err());
    }

    #[test]
    fn resolves_macos_app_bundle_executable_when_program_not_in_path() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("rtermx-bundle-test-{}-{nanos}", std::process::id()));
        let bundle = root.join("FakeTerm.app");
        let macos_dir = bundle.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();
        let fake_bin = macos_dir.join("rtermx-fake-term-bin");
        std::fs::write(&fake_bin, b"#!/bin/sh\nexit 0\n").unwrap();

        let mut term = rtermx_core::ExternalTerminalProfile::custom(
            "faketerm",
            "FakeTerm",
            "rtermx-fake-term-bin",
        );
        term.app_bundle = Some(bundle.display().to_string());

        let detected = detect_installed_terminals(&[term.clone()]);
        assert_eq!(detected.len(), 1);
        assert!(detected[0].available);
        assert_eq!(detected[0].resolved_path.as_ref(), Some(&fake_bin));

        let launcher = RecordingLauncher::default();
        let profile = ConnectionProfile::new(
            "local-fake",
            "Fake",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
        );
        let spec = launch_profile_in_terminal(&profile, &term, &launcher).unwrap();
        assert_eq!(spec.program, fake_bin.display().to_string());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_launcher_surfaces_macos_open_errors_instead_of_silently_succeeding() {
        let spec = LaunchSpec {
            program: "open".into(),
            args: vec!["-na".into(), "NonExistentRtermxTestApp99999".into()],
            working_dir: None,
            env: Default::default(),
        };
        let err = SystemTerminalLauncher.launch(&spec).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("failed to launch external terminal"),
            "expected macOS open failure to surface as ProtocolError::Io, got: {msg}"
        );
    }
}
