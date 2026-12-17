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

#[test]
fn refresh_catalog_from_file_url_and_install_on_demand_e2e() {
    let sample_bin = PathBuf::from(env!("CARGO_BIN_EXE_rtermx-plugin-sample"));
    let root = unique_temp_dir("catalog-url");
    let plugins_dir = root.join("plugins");
    let state_path = root.join("plugins.toml");
    let bucket_dir = root.join("s3-root");
    fs::create_dir_all(&bucket_dir).unwrap();

    let sha = compute_file_sha256_hex(&sample_bin).unwrap();
    let target = current_target_triple();
    let mut catalog = rtermx_plugins::default_official_catalog();
    catalog
        .plugins
        .iter_mut()
        .find(|p| p.id == "rtermx-plugin-s3")
        .unwrap()
        .artifacts
        .insert(
            target.clone(),
            PluginArtifact {
                url: format!("file://{}", sample_bin.display()),
                sha256: sha,
                entrypoint: if cfg!(windows) {
                    "rtermx-plugin-s3.exe".into()
                } else {
                    "rtermx-plugin-s3".into()
                },
                size_kb: 256,
            },
        );
    let catalog_path = root.join("catalog.json");
    fs::write(
        &catalog_path,
        serde_json::to_string_pretty(&catalog).unwrap(),
    )
    .unwrap();

    let manager = Arc::new(Mutex::new(PluginManager::new(&plugins_dir, &state_path)));
    let registry = build_desktop_registry(Arc::clone(&manager));

    {
        let mut mgr = manager.lock().unwrap();
        let catalog_url = format!("file://{}", catalog_path.display());
        let count = mgr
            .refresh_catalog_from_url(&catalog_url, &DesktopPluginDownloader)
            .unwrap();
        assert_eq!(count, 3);
        mgr.install_from_catalog("rtermx-plugin-s3", &target, &DesktopPluginDownloader)
            .unwrap();
    }

    let s3_profile = ConnectionProfile::new(
        "s3-cat",
        "Catalog S3",
        ConnectionConfig::S3(S3Config {
            bucket: "cat-bucket".into(),
            region: "us-east-1".into(),
            prefix: bucket_dir.display().to_string(),
            ..S3Config::default()
        }),
    );
    let remote = registry.open_remote_fs(&s3_profile).unwrap();
    remote.write_bytes("ok.txt", b"from-catalog-url").unwrap();
    assert_eq!(
        remote.read_bytes("ok.txt", 64).unwrap(),
        b"from-catalog-url"
    );
    drop(remote);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn crashing_plugin_surfaces_stderr_and_protocol_mismatch_is_rejected() {
    use rtermx_plugins::{
        PLUGIN_API_VERSION, PluginCapability, PluginManifest, compute_sha256_hex,
    };

    let root = unique_temp_dir("crash-diag");
    let plugins_dir = root.join("plugins");
    let state_path = root.join("plugins.toml");

    // 1. Plugin that writes an error to stderr and exits immediately during handshake.
    let crash_script = b"#!/bin/sh\necho 'fatal: missing credentials' >&2\nexit 1\n";
    let crash_manifest = PluginManifest {
        id: "rtermx-plugin-s3".into(),
        name: "Crashing S3".into(),
        version: "0.1.0".into(),
        api_version: PLUGIN_API_VERSION,
        description: "Test crash diagnostics".into(),
        author: "test".into(),
        license: "MIT".into(),
        homepage: None,
        protocols: vec![ProtocolKind::S3],
        capabilities: vec![PluginCapability::RemoteFs],
        entrypoint: "crash.sh".into(),
        checksum_sha256: compute_sha256_hex(crash_script),
    };

    let manager = Arc::new(Mutex::new(PluginManager::new(&plugins_dir, &state_path)));
    manager
        .lock()
        .unwrap()
        .install_raw_plugin(crash_manifest, crash_script)
        .unwrap();
    let registry = build_desktop_registry(Arc::clone(&manager));

    let s3_profile = ConnectionProfile::new(
        "s3-crash",
        "Crash S3",
        ConnectionConfig::S3(S3Config {
            bucket: "demo".into(),
            region: "us-east-1".into(),
            ..S3Config::default()
        }),
    );
    let err = match registry.open_remote_fs(&s3_profile) {
        Ok(_) => panic!("crashing plugin should fail to connect"),
        Err(err) => err,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("missing credentials"),
        "expected plugin stderr in error message, got: {msg}"
    );

    // 2. Plugin whose handshake claims SMB only must be rejected when opened for S3.
    let mismatch_script = br#"#!/bin/sh
read line
echo '{"id":1,"result":{"plugin_id":"rtermx-plugin-s3","version":"0.1.0","api_version":1,"protocols":["smb"],"capabilities":["remote_fs"]}}'
"#;
    let mismatch_manifest = PluginManifest {
        id: "rtermx-plugin-s3".into(),
        name: "Mismatch S3".into(),
        version: "0.1.0".into(),
        api_version: PLUGIN_API_VERSION,
        description: "Protocol mismatch test".into(),
        author: "test".into(),
        license: "MIT".into(),
        homepage: None,
        protocols: vec![ProtocolKind::S3],
        capabilities: vec![PluginCapability::RemoteFs],
        entrypoint: "mismatch.sh".into(),
        checksum_sha256: compute_sha256_hex(mismatch_script),
    };
    manager
        .lock()
        .unwrap()
        .install_raw_plugin(mismatch_manifest, mismatch_script)
        .unwrap();
    let mismatch_err = match registry.open_remote_fs(&s3_profile) {
        Ok(_) => panic!("mismatched protocol handshake should fail"),
        Err(err) => err,
    };
    assert!(
        mismatch_err
            .to_string()
            .contains("does not support protocol"),
        "unexpected error: {mismatch_err}"
    );

    // 3. Hung plugin that stops responding after connect must NOT deadlock ProcessRemoteFs::drop!
    let hung_script = br#"#!/bin/sh
read line1
echo '{"id":1,"result":{"plugin_id":"rtermx-plugin-s3","version":"0.1.0","api_version":1,"protocols":["s3"],"capabilities":["remote_fs"]}}'
read line2
echo '{"id":2,"result":{"session_id":"sess-1","protocol":"s3","root_path":"/"}}'
sleep 30
"#;
    let hung_manifest = PluginManifest {
        id: "rtermx-plugin-s3".into(),
        name: "Hung S3".into(),
        version: "0.1.0".into(),
        api_version: PLUGIN_API_VERSION,
        description: "Hung drop test".into(),
        author: "test".into(),
        license: "MIT".into(),
        homepage: None,
        protocols: vec![ProtocolKind::S3],
        capabilities: vec![PluginCapability::RemoteFs],
        entrypoint: "hung.sh".into(),
        checksum_sha256: compute_sha256_hex(hung_script),
    };
    manager
        .lock()
        .unwrap()
        .install_raw_plugin(hung_manifest, hung_script)
        .unwrap();
    let hung_remote = registry.open_remote_fs(&s3_profile).unwrap();
    let drop_start = std::time::Instant::now();
    drop(hung_remote);
    assert!(
        drop_start.elapsed() < std::time::Duration::from_secs(2),
        "ProcessRemoteFs::drop deadlocked on hung plugin ({:?})",
        drop_start.elapsed()
    );

    let _ = fs::remove_dir_all(&root);
}
