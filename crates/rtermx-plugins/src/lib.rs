//! Lightweight, platform-agnostic plugin SDK, manifest validation, SHA-256 verified on-demand
//! installation, official catalog (SFTP / SMB / S3), and NDJSON JSON-RPC wire protocol.
//!
//! By moving heavy protocol implementations (SFTP, SMB, S3) into on-demand plugins, the core
//! `rtermx` application remains small, fast to compile, and completely free of `unsafe` FFI/ABI
//! coupling.

mod catalog;
mod error;
mod manager;
mod manifest;
mod provider;
mod wire;

pub use catalog::{
    PluginArtifact, PluginCatalog, PluginCatalogEntry, current_target_triple,
    default_official_catalog,
};
pub use error::PluginError;
pub use manager::{
    InstalledPlugin, PluginDownloader, PluginInstallStatus, PluginManager, PluginRecord,
    compute_file_sha256_hex, compute_sha256_hex,
};
pub use manifest::{
    PLUGIN_API_VERSION, PluginCapability, PluginManifest, validate_plugin_id,
    validate_safe_relative_path, validate_sha256_hex,
};
pub use provider::{RemoteFsProvider, ShellProvider};
pub use wire::{
    FsBytesResult, FsCloseParams, FsConnectParams, FsConnectResult, FsEntriesResult, FsPathParams,
    FsReadParams, FsRenameParams, FsStatResult, FsWriteParams, HandshakeInfo, MAX_RPC_LINE_BYTES,
    OkResult, PluginRequest, PluginResponse, PluginRpcError, decode_bytes_base64,
    encode_bytes_base64, methods, read_bounded_line, rpc_error_to_protocol_error,
    serve_remote_fs_loop,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rtermx_core::{
        ConnectionConfig, FileEntry, FileKind, ProtocolError, ProtocolKind, RemoteFs, S3Config,
    };

    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rtermx-plugin-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct MapDownloader(BTreeMap<String, Vec<u8>>);

    impl PluginDownloader for MapDownloader {
        fn download(&self, url: &str) -> Result<Vec<u8>, PluginError> {
            self.0
                .get(url)
                .cloned()
                .ok_or_else(|| PluginError::DownloadFailed {
                    url: url.to_string(),
                    detail: "not in mock map".to_string(),
                })
        }
    }

    #[test]
    fn manifest_rejects_traversal_absolute_paths_and_bad_checksums() {
        let valid_sha = compute_sha256_hex(b"hello");
        let base = PluginManifest {
            id: "rtermx-plugin-s3".into(),
            name: "S3".into(),
            version: "0.1.0".into(),
            api_version: PLUGIN_API_VERSION,
            description: "desc".into(),
            author: "AyasukaRan".into(),
            license: "MIT".into(),
            homepage: None,
            protocols: vec![ProtocolKind::S3],
            capabilities: vec![PluginCapability::RemoteFs],
            entrypoint: "bin/rtermx-plugin-s3".into(),
            checksum_sha256: valid_sha,
        };
        assert!(base.validate().is_ok());

        let mut bad_id = base.clone();
        bad_id.id = "../escape".into();
        assert!(matches!(bad_id.validate(), Err(PluginError::UnsafePath(_))));

        let mut bad_entry = base.clone();
        bad_entry.entrypoint = "../../etc/passwd".into();
        assert!(matches!(
            bad_entry.validate(),
            Err(PluginError::UnsafePath(_))
        ));

        let mut abs_entry = base.clone();
        abs_entry.entrypoint = "/usr/bin/sh".into();
        assert!(matches!(
            abs_entry.validate(),
            Err(PluginError::UnsafePath(_))
        ));

        let mut bad_sha = base.clone();
        bad_sha.checksum_sha256 = "not-a-sha".into();
        assert!(matches!(
            bad_sha.validate(),
            Err(PluginError::InvalidManifest(_))
        ));
    }

    #[test]
    fn catalog_on_demand_install_verifies_sha256_persists_enable_and_detects_tampering() {
        let root = unique_temp_dir("manager");
        let plugins_dir = root.join("plugins");
        let state_path = root.join("plugins.toml");

        let binary_payload = b"#!/bin/sh\necho ok\n".to_vec();
        let expected_sha = compute_sha256_hex(&binary_payload);
        let url = "https://example.invalid/rtermx-plugin-s3".to_string();

        let mut manager = PluginManager::new(&plugins_dir, &state_path);
        // Attach a test artifact for our target triple to the S3 catalog entry.
        let target = current_target_triple();
        let s3_entry = manager
            .catalog_mut()
            .plugins
            .iter_mut()
            .find(|p| p.id == "rtermx-plugin-s3")
            .unwrap();
        s3_entry.artifacts.insert(
            target.clone(),
            PluginArtifact {
                url: url.clone(),
                sha256: expected_sha.clone(),
                entrypoint: "rtermx-plugin-s3".into(),
                size_kb: 1,
            },
        );

        // 1. Tampered payload must be rejected before installation.
        let bad_downloader = MapDownloader(BTreeMap::from([(url.clone(), b"tampered".to_vec())]));
        assert!(matches!(
            manager.install_from_catalog("rtermx-plugin-s3", &target, &bad_downloader),
            Err(PluginError::ChecksumMismatch { .. })
        ));
        assert!(
            manager
                .find_ready_plugin(ProtocolKind::S3, PluginCapability::RemoteFs)
                .is_none()
        );

        // 2. Valid payload installs cleanly and becomes ready immediately.
        let good_downloader = MapDownloader(BTreeMap::from([(url, binary_payload)]));
        let installed = manager
            .install_from_catalog("rtermx-plugin-s3", &target, &good_downloader)
            .unwrap();
        assert_eq!(installed.status, PluginInstallStatus::InstalledEnabled);
        assert!(
            manager
                .find_ready_plugin(ProtocolKind::S3, PluginCapability::RemoteFs)
                .is_some()
        );

        // 3. Disabling persists across a fresh PluginManager reload and blocks verify_before_spawn!
        manager.set_enabled("rtermx-plugin-s3", false).unwrap();
        let reloaded = PluginManager::new(&plugins_dir, &state_path);
        assert_eq!(
            reloaded.get_installed("rtermx-plugin-s3").unwrap().status,
            PluginInstallStatus::InstalledDisabled
        );
        assert!(matches!(
            reloaded.verify_before_spawn("rtermx-plugin-s3"),
            Err(PluginError::Disabled(_))
        ));
        assert!(
            reloaded
                .find_ready_plugin(ProtocolKind::S3, PluginCapability::RemoteFs)
                .is_none()
        );

        // 4. Tampering with the installed binary on disk is caught on scan, blocks re-enabling,
        //    and blocks verify_before_spawn!
        manager.set_enabled("rtermx-plugin-s3", true).unwrap();
        fs::write(&installed.entrypoint_path, b"corrupted-binary").unwrap();
        let mut tampered_check = PluginManager::new(&plugins_dir, &state_path);
        assert!(matches!(
            tampered_check
                .get_installed("rtermx-plugin-s3")
                .unwrap()
                .status,
            PluginInstallStatus::ChecksumMismatch { .. }
        ));
        assert!(matches!(
            tampered_check.set_enabled("rtermx-plugin-s3", true),
            Err(PluginError::ChecksumMismatch { .. })
        ));
        assert!(matches!(
            tampered_check.verify_before_spawn("rtermx-plugin-s3"),
            Err(PluginError::ChecksumMismatch { .. })
        ));

        // 5. Uninstall removes directory cleanly.
        tampered_check.uninstall("rtermx-plugin-s3").unwrap();
        assert!(!installed.install_dir.exists());
        assert!(tampered_check.get_installed("rtermx-plugin-s3").is_none());

        // 6. Install from local directory verifies manifest + SHA-256 and copies safely.
        let local_pkg = root.join("local-smb-pkg");
        fs::create_dir_all(&local_pkg).unwrap();
        let smb_bin = b"#!/bin/sh\necho smb\n";
        fs::write(local_pkg.join("rtermx-plugin-smb"), smb_bin).unwrap();
        let smb_manifest = PluginManifest {
            id: "rtermx-plugin-smb".into(),
            name: "Local SMB".into(),
            version: "0.2.0".into(),
            api_version: PLUGIN_API_VERSION,
            description: "Local test SMB".into(),
            author: "AyasukaRan".into(),
            license: "MIT".into(),
            homepage: None,
            protocols: vec![ProtocolKind::Smb],
            capabilities: vec![PluginCapability::RemoteFs],
            entrypoint: "rtermx-plugin-smb".into(),
            checksum_sha256: compute_sha256_hex(smb_bin),
        };
        fs::write(
            local_pkg.join("plugin.toml"),
            toml::to_string_pretty(&smb_manifest).unwrap(),
        )
        .unwrap();
        let installed_smb = tampered_check.install_from_local_dir(&local_pkg).unwrap();
        assert_eq!(installed_smb.status, PluginInstallStatus::InstalledEnabled);
        assert!(
            tampered_check
                .verify_before_spawn("rtermx-plugin-smb")
                .is_ok()
        );

        let _ = fs::remove_dir_all(&root);
    }

    struct InMemoryFs {
        protocol: ProtocolKind,
        files: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
    }

    impl RemoteFs for InMemoryFs {
        fn protocol(&self) -> ProtocolKind {
            self.protocol
        }
        fn root_path(&self) -> String {
            "/".to_string()
        }
        fn list_dir(&self, _path: &str) -> Result<Vec<FileEntry>, ProtocolError> {
            let guard = self.files.lock().unwrap();
            Ok(guard
                .iter()
                .map(|(name, bytes)| FileEntry {
                    name: name.clone(),
                    path: format!("/{name}"),
                    kind: FileKind::File,
                    size: bytes.len() as u64,
                    modified_epoch_secs: None,
                    readonly: false,
                })
                .collect())
        }
        fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError> {
            let key = path.trim_start_matches('/');
            let guard = self.files.lock().unwrap();
            let bytes = guard
                .get(key)
                .ok_or_else(|| ProtocolError::NotFound(path.to_string()))?;
            Ok(FileEntry {
                name: key.to_string(),
                path: path.to_string(),
                kind: FileKind::File,
                size: bytes.len() as u64,
                modified_epoch_secs: None,
                readonly: false,
            })
        }
        fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError> {
            let key = path.trim_start_matches('/');
            let guard = self.files.lock().unwrap();
            let bytes = guard
                .get(key)
                .ok_or_else(|| ProtocolError::NotFound(path.to_string()))?;
            Ok(bytes[..bytes.len().min(max_bytes)].to_vec())
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError> {
            let key = path.trim_start_matches('/').to_string();
            self.files.lock().unwrap().insert(key, data.to_vec());
            Ok(())
        }
        fn mkdir(&self, _path: &str) -> Result<(), ProtocolError> {
            Ok(())
        }
        fn remove(&self, path: &str) -> Result<(), ProtocolError> {
            let key = path.trim_start_matches('/');
            self.files
                .lock()
                .unwrap()
                .remove(key)
                .map(|_| ())
                .ok_or_else(|| ProtocolError::NotFound(path.to_string()))
        }
        fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
            let mut guard = self.files.lock().unwrap();
            let data = guard
                .remove(from.trim_start_matches('/'))
                .ok_or_else(|| ProtocolError::NotFound(from.to_string()))?;
            guard.insert(to.trim_start_matches('/').to_string(), data);
            Ok(())
        }
    }

    #[test]
    fn wire_loop_executes_handshake_connect_write_read_list_and_shutdown() {
        let s3_cfg = ConnectionConfig::S3(S3Config {
            bucket: "demo".into(),
            region: "us-east-1".into(),
            ..S3Config::default()
        });
        let requests = [
            PluginRequest {
                id: 1,
                method: methods::HANDSHAKE.into(),
                params: serde_json::json!({}),
            },
            PluginRequest {
                id: 2,
                method: methods::FS_CONNECT.into(),
                params: serde_json::to_value(FsConnectParams { config: s3_cfg }).unwrap(),
            },
            PluginRequest {
                id: 3,
                method: methods::FS_WRITE_BYTES.into(),
                params: serde_json::to_value(FsWriteParams {
                    session_id: "sess-1".into(),
                    path: "/hello.txt".into(),
                    data_base64: encode_bytes_base64(b"hello plugin"),
                })
                .unwrap(),
            },
            PluginRequest {
                id: 4,
                method: methods::FS_READ_BYTES.into(),
                params: serde_json::to_value(FsReadParams {
                    session_id: "sess-1".into(),
                    path: "/hello.txt".into(),
                    max_bytes: 64,
                })
                .unwrap(),
            },
            PluginRequest {
                id: 5,
                method: methods::SHUTDOWN.into(),
                params: serde_json::json!({}),
            },
        ];

        let mut input = String::new();
        for req in &requests {
            input.push_str(&serde_json::to_string(req).unwrap());
            input.push('\n');
        }
        let mut output = Vec::new();
        let info = HandshakeInfo {
            plugin_id: "rtermx-plugin-s3".into(),
            version: "0.1.0".into(),
            api_version: PLUGIN_API_VERSION,
            protocols: vec![ProtocolKind::S3],
            capabilities: vec![PluginCapability::RemoteFs],
        };

        serve_remote_fs_loop(info, Cursor::new(input), &mut output, |_| {
            Ok(Box::new(InMemoryFs {
                protocol: ProtocolKind::S3,
                files: std::sync::Mutex::new(BTreeMap::new()),
            }))
        })
        .unwrap();

        let responses: Vec<PluginResponse> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(responses.len(), 5);
        assert!(responses.iter().all(|r| r.error.is_none()));

        let read_res: FsBytesResult =
            serde_json::from_value(responses[3].result.clone().unwrap()).unwrap();
        assert_eq!(
            decode_bytes_base64(&read_res.data_base64).unwrap(),
            b"hello plugin"
        );
    }

    #[test]
    fn scan_rejects_mismatched_dir_id_and_catalog_refresh_validates_toml_and_json() {
        let root = unique_temp_dir("security");
        let plugins_dir = root.join("plugins");
        let state_path = root.join("plugins.toml");

        // Place a rogue directory whose folder name does not match manifest.id.
        let rogue_dir = plugins_dir.join("rogue-folder");
        fs::create_dir_all(&rogue_dir).unwrap();
        let bin_bytes = b"#!/bin/sh\necho rogue\n";
        fs::write(rogue_dir.join("bin"), bin_bytes).unwrap();
        let rogue_manifest = PluginManifest {
            id: "rtermx-plugin-s3".into(),
            name: "Rogue S3".into(),
            version: "0.1.0".into(),
            api_version: PLUGIN_API_VERSION,
            description: "Attempted shadowing".into(),
            author: "attacker".into(),
            license: "MIT".into(),
            homepage: None,
            protocols: vec![ProtocolKind::S3],
            capabilities: vec![PluginCapability::RemoteFs],
            entrypoint: "bin".into(),
            checksum_sha256: compute_sha256_hex(bin_bytes),
        };
        fs::write(
            rogue_dir.join("plugin.toml"),
            toml::to_string_pretty(&rogue_manifest).unwrap(),
        )
        .unwrap();

        let mut mgr = PluginManager::new(&plugins_dir, &state_path);
        assert!(
            mgr.get_installed("rtermx-plugin-s3").is_none(),
            "directory name mismatch must be ignored by scan()"
        );

        // Catalog refresh from TOML and JSON URLs validates and loads entries.
        let mut custom_catalog = default_official_catalog();
        let target = current_target_triple();
        custom_catalog.plugins[2].artifacts.insert(
            target.clone(),
            PluginArtifact {
                url: "https://example.invalid/s3-bin".into(),
                sha256: compute_sha256_hex(bin_bytes),
                entrypoint: "rtermx-plugin-s3".into(),
                size_kb: 12,
            },
        );
        let toml_payload = toml::to_string_pretty(&custom_catalog)
            .unwrap()
            .into_bytes();
        let json_payload = serde_json::to_vec(&custom_catalog).unwrap();

        let mut bad_catalog = custom_catalog.clone();
        bad_catalog.plugins[2]
            .artifacts
            .get_mut(&target)
            .unwrap()
            .url = "http://insecure.invalid/s3-bin".into();
        let bad_payload = toml::to_string_pretty(&bad_catalog).unwrap().into_bytes();

        let dl = MapDownloader(BTreeMap::from([
            ("https://example.invalid/catalog.toml".into(), toml_payload),
            ("https://example.invalid/catalog.json".into(), json_payload),
            ("https://example.invalid/bad.toml".into(), bad_payload),
        ]));

        assert_eq!(
            mgr.refresh_catalog_from_url("https://example.invalid/catalog.toml", &dl)
                .unwrap(),
            3
        );
        assert!(
            mgr.catalog()
                .find("rtermx-plugin-s3")
                .unwrap()
                .artifacts
                .contains_key(&target)
        );
        assert_eq!(
            mgr.refresh_catalog_from_url("https://example.invalid/catalog.json", &dl)
                .unwrap(),
            3
        );
        assert!(matches!(
            mgr.refresh_catalog_from_url("https://example.invalid/bad.toml", &dl),
            Err(PluginError::DownloadFailed { .. })
        ));

        // Oversized RPC line must fail cleanly instead of OOMing.
        let huge = format!("{}\n", "a".repeat(128));
        assert!(matches!(
            read_bounded_line(&mut Cursor::new(huge), 64, "<test>"),
            Err(PluginError::Rpc { ref code, .. }) if code == "frame_too_large"
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_blocked_on_scan_and_local_install() {
        use std::os::unix::fs::symlink;

        let root = unique_temp_dir("symlink");
        let outside_file = root.join("secret.bin");
        let payload = b"outside-file-bytes";
        fs::write(&outside_file, payload).unwrap();
        let sha = compute_sha256_hex(payload);

        // 1. Local dir install with symlink pointing outside source dir must be rejected!
        let local_pkg = root.join("pkg");
        fs::create_dir_all(&local_pkg).unwrap();
        symlink(&outside_file, local_pkg.join("plugin-bin")).unwrap();
        let manifest = PluginManifest {
            id: "rtermx-plugin-sftp".into(),
            name: "Escaping SFTP".into(),
            version: "0.1.0".into(),
            api_version: PLUGIN_API_VERSION,
            description: "Symlink escape test".into(),
            author: "test".into(),
            license: "MIT".into(),
            homepage: None,
            protocols: vec![ProtocolKind::Sftp],
            capabilities: vec![PluginCapability::RemoteFs],
            entrypoint: "plugin-bin".into(),
            checksum_sha256: sha.clone(),
        };
        fs::write(
            local_pkg.join("plugin.toml"),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let plugins_dir = root.join("plugins");
        let state_path = root.join("plugins.toml");
        let mut mgr = PluginManager::new(&plugins_dir, &state_path);
        assert!(matches!(
            mgr.install_from_local_dir(&local_pkg),
            Err(PluginError::UnsafePath(_))
        ));

        // 2. Pre-existing installed dir with symlink escaping install_dir must NOT be marked ready!
        let installed_dir = plugins_dir.join("rtermx-plugin-sftp");
        fs::create_dir_all(&installed_dir).unwrap();
        symlink(&outside_file, installed_dir.join("plugin-bin")).unwrap();
        fs::write(
            installed_dir.join("plugin.toml"),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        mgr.scan().unwrap();
        assert!(matches!(
            mgr.get_installed("rtermx-plugin-sftp").unwrap().status,
            PluginInstallStatus::UnsafePath(_)
        ));
        assert!(
            mgr.find_ready_plugin(ProtocolKind::Sftp, PluginCapability::RemoteFs)
                .is_none()
        );
        assert!(matches!(
            mgr.set_enabled("rtermx-plugin-sftp", true),
            Err(PluginError::UnsafePath(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }
}
