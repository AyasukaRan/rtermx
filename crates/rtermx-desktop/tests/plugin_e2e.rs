use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, FileKind, ProtocolError, ProtocolKind, S3Config,
    SftpConfig,
};
use rtermx_desktop::{DesktopPluginDownloader, build_desktop_registry};
use rtermx_plugins::{
    PluginArtifact, PluginManager, compute_file_sha256_hex, current_target_triple,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rtermx-plugin-e2e-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn on_demand_plugin_download_verify_spawn_and_remote_fs_crud_e2e() {
    let sample_bin = PathBuf::from(env!("CARGO_BIN_EXE_rtermx-plugin-sample"));
    assert!(
        sample_bin.is_file(),
        "expected compiled sample plugin at {}",
        sample_bin.display()
    );

    let root = unique_temp_dir("full");
    let plugins_dir = root.join("plugins");
    let state_path = root.join("plugins.toml");
    let mock_bucket_dir = root.join("bucket-data");
    fs::create_dir_all(&mock_bucket_dir).unwrap();

    let manager = Arc::new(Mutex::new(PluginManager::new(&plugins_dir, &state_path)));
    let registry = build_desktop_registry(Arc::clone(&manager));

    let s3_profile = ConnectionProfile::new(
        "s3-demo",
        "Demo Bucket",
        ConnectionConfig::S3(S3Config {
            bucket: "demo-bucket".into(),
            region: "us-east-1".into(),
            prefix: mock_bucket_dir.display().to_string(),
            ..S3Config::default()
        }),
    );

    // 1. Before installing the plugin, opening S3 cleanly reports PluginRequired.
    assert!(matches!(
        registry.open_remote_fs(&s3_profile),
        Err(ProtocolError::PluginRequired {
            protocol: ProtocolKind::S3,
            ref plugin_id,
            ..
        }) if plugin_id == "rtermx-plugin-s3"
    ));

    // 2. Register a file:// artifact pointing at the compiled sample plugin with real SHA-256,
    //    and install it on demand via DesktopPluginDownloader.
    let sha = compute_file_sha256_hex(&sample_bin).unwrap();
    let target = current_target_triple();
    let entrypoint_name = if cfg!(windows) {
        "rtermx-plugin-s3.exe"
    } else {
        "rtermx-plugin-s3"
    };
    {
        let mut mgr = manager.lock().unwrap();
        let entry = mgr
            .catalog_mut()
            .plugins
            .iter_mut()
            .find(|p| p.id == "rtermx-plugin-s3")
            .unwrap();
        entry.artifacts.insert(
            target.clone(),
            PluginArtifact {
                url: format!("file://{}", sample_bin.display()),
                sha256: sha,
                entrypoint: entrypoint_name.to_string(),
                size_kb: 256,
            },
        );
        mgr.install_from_catalog("rtermx-plugin-s3", &target, &DesktopPluginDownloader)
            .unwrap();
    }

    // 3. Now opening the exact same S3 profile dynamically spawns the installed plugin subprocess
    //    and executes full RemoteFs operations over NDJSON JSON-RPC stdio!
    let remote = registry.open_remote_fs(&s3_profile).unwrap();
    assert_eq!(remote.protocol(), ProtocolKind::S3);

    remote.mkdir("logs").unwrap();
    remote
        .write_bytes("logs/hello.txt", b"loaded dynamically from plugin!")
        .unwrap();

    let root_entries = remote.list_dir("").unwrap();
    assert_eq!(root_entries.len(), 1);
    assert_eq!(root_entries[0].name, "logs");
    assert_eq!(root_entries[0].kind, FileKind::Directory);

    let data = remote.read_bytes("logs/hello.txt", 1024).unwrap();
    assert_eq!(data, b"loaded dynamically from plugin!");

    let stat = remote.stat("logs/hello.txt").unwrap();
    assert_eq!(stat.size, 31);

    remote.rename("logs/hello.txt", "logs/moved.txt").unwrap();
    assert!(matches!(
        remote.stat("logs/hello.txt"),
        Err(ProtocolError::NotFound(_))
    ));
    assert_eq!(
        remote.read_bytes("logs/moved.txt", 64).unwrap(),
        b"loaded dynamically from plugin!"
    );

    remote.remove("logs").unwrap();
    assert!(remote.list_dir("").unwrap().is_empty());
    drop(remote);

    // 4. Other protocol plugins (e.g. SFTP) are STILL not installed, proving per-protocol on-demand loading.
    let sftp_profile = ConnectionProfile::new(
        "sftp-demo",
        "Demo SFTP",
        ConnectionConfig::Sftp(SftpConfig {
            host: "files.internal".into(),
            port: 22,
            username: "ops".into(),
            ..SftpConfig::default()
        }),
    );
    assert!(matches!(
        registry.open_remote_fs(&sftp_profile),
        Err(ProtocolError::PluginRequired {
            protocol: ProtocolKind::Sftp,
            ..
        })
    ));

    // 5. Disabling the S3 plugin immediately blocks opening S3 again.
    manager
        .lock()
        .unwrap()
        .set_enabled("rtermx-plugin-s3", false)
        .unwrap();
    assert!(matches!(
        registry.open_remote_fs(&s3_profile),
        Err(ProtocolError::PluginRequired {
            protocol: ProtocolKind::S3,
            ..
        })
    ));

    // 6. Re-enable, then tamper with binary on disk -> spawn MUST be rejected with checksum error!
    {
        let mut mgr = manager.lock().unwrap();
        mgr.set_enabled("rtermx-plugin-s3", true).unwrap();
        let installed = mgr.get_installed("rtermx-plugin-s3").unwrap().clone();
        fs::write(&installed.entrypoint_path, b"tampered!").unwrap();
    }
    assert!(matches!(
        registry.open_remote_fs(&s3_profile),
        Err(ProtocolError::PluginError { .. })
    ));

    let _ = fs::remove_dir_all(&root);
}
