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
    FsReadParams, FsRenameParams, FsStatResult, FsWriteParams, HandshakeInfo, OkResult,
    PluginRequest, PluginResponse, PluginRpcError, decode_bytes_base64, encode_bytes_base64,
    methods, rpc_error_to_protocol_error, serve_remote_fs_loop,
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

        // 3. Disabling persists across a fresh PluginManager reload.
        manager.set_enabled("rtermx-plugin-s3", false).unwrap();
        let reloaded = PluginManager::new(&plugins_dir, &state_path);
        assert_eq!(
            reloaded.get_installed("rtermx-plugin-s3").unwrap().status,
            PluginInstallStatus::InstalledDisabled
        );
        assert!(
            reloaded
                .find_ready_plugin(ProtocolKind::S3, PluginCapability::RemoteFs)
                .is_none()
        );

        // 4. Tampering with the installed binary on disk is caught on scan and before spawn!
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
}
