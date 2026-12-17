//! Platform-agnostic protocol registry, endpoint probing, and local filesystem backend for
//! `rtermx`.
//!
//! Storage protocols (SFTP, SMB, S3) are dispatched dynamically through [`ProtocolRegistry`]
//! to on-demand plugins, keeping the core crate free of heavy protocol SDKs and desktop PTY deps.

mod connectors;
mod local_fs;
mod probe;

pub use connectors::{
    BackendStatus, ProtocolDescriptor, ProtocolRegistry, describe_protocol,
    describe_protocol_with_plugins,
};
pub use local_fs::LocalFs;
pub use probe::{ProbeReport, probe_connection};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use rtermx_core::{
        ConnectionConfig, ConnectionProfile, FileKind, ProtocolError, ProtocolKind, RemoteFs,
        S3Config, SftpConfig, SmbConfig, SshConfig, TerminalSize,
    };
    use rtermx_plugins::RemoteFsProvider;

    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rtermx-proto-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn local_fs_crud_and_sorting() {
        let root = unique_temp_dir("localfs");
        let fs_client = LocalFs::new(&root);

        fs_client.mkdir("zeta-dir").unwrap();
        fs_client.mkdir("alpha-dir").unwrap();
        fs_client
            .write_bytes("beta.txt", b"hello rtermx world")
            .unwrap();
        fs_client.write_bytes("alpha.txt", b"short").unwrap();

        let entries = fs_client.list_dir("").unwrap();
        let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(
            names,
            vec![
                ("alpha-dir", FileKind::Directory),
                ("zeta-dir", FileKind::Directory),
                ("alpha.txt", FileKind::File),
                ("beta.txt", FileKind::File),
            ]
        );

        let truncated = fs_client.read_bytes("beta.txt", 5).unwrap();
        assert_eq!(truncated, b"hello");

        let stat = fs_client.stat("beta.txt").unwrap();
        assert_eq!(stat.size, 18);
        assert_eq!(stat.kind, FileKind::File);

        fs_client.rename("alpha.txt", "renamed.txt").unwrap();
        assert!(matches!(
            fs_client.stat("alpha.txt"),
            Err(ProtocolError::NotFound(_))
        ));
        assert_eq!(fs_client.read_bytes("renamed.txt", 64).unwrap(), b"short");

        fs_client.remove("zeta-dir").unwrap();
        fs_client.remove("renamed.txt").unwrap();
        assert_eq!(fs_client.list_dir("").unwrap().len(), 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn probe_detects_reachable_and_unreachable_tcp_endpoints() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_port = listener.local_addr().unwrap().port();

        let ssh_ok = ConnectionProfile::new(
            "ssh-local-test",
            "Local Listener",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                port: open_port,
                username: "tester".into(),
                ..SshConfig::default()
            }),
        );
        let report = probe_connection(&ssh_ok, Duration::from_secs(2)).unwrap();
        assert!(
            report.reachable,
            "expected open listener to be reachable: {report:?}"
        );

        drop(listener);
        let report_closed = probe_connection(&ssh_ok, Duration::from_secs(1)).unwrap();
        assert!(
            !report_closed.reachable,
            "expected dropped listener to be unreachable: {report_closed:?}"
        );
    }

    struct StubS3Provider(PathBuf);

    impl RemoteFsProvider for StubS3Provider {
        fn provider_name(&self) -> &'static str {
            "stub-s3-plugin"
        }
        fn supports_protocol(&self, kind: ProtocolKind) -> bool {
            kind == ProtocolKind::S3
        }
        fn open_remote_fs(
            &self,
            _profile: &ConnectionProfile,
        ) -> Result<Box<dyn RemoteFs>, ProtocolError> {
            Ok(Box::new(LocalFs::new(&self.0)))
        }
    }

    #[test]
    fn protocol_registry_requires_plugins_for_sftp_smb_s3_and_dispatches_when_registered() {
        let mut registry = ProtocolRegistry::new();

        let ssh = ConnectionProfile::new(
            "ssh-1",
            "SSH",
            ConnectionConfig::Ssh(SshConfig {
                host: "example.com".into(),
                port: 22,
                username: "alice".into(),
                ..SshConfig::default()
            }),
        );
        assert!(matches!(
            registry.open_shell_session(&ssh, TerminalSize::default(), None),
            Err(ProtocolError::NotYetImplemented {
                protocol: ProtocolKind::Ssh,
                ..
            })
        ));

        let sftp = ConnectionProfile::new(
            "sftp-1",
            "SFTP",
            ConnectionConfig::Sftp(SftpConfig {
                host: "example.com".into(),
                port: 22,
                username: "alice".into(),
                ..SftpConfig::default()
            }),
        );
        assert!(matches!(
            registry.open_remote_fs(&sftp),
            Err(ProtocolError::PluginRequired {
                protocol: ProtocolKind::Sftp,
                ref plugin_id,
                ..
            }) if plugin_id == "rtermx-plugin-sftp"
        ));

        let smb = ConnectionProfile::new(
            "smb-1",
            "SMB",
            ConnectionConfig::Smb(SmbConfig {
                host: "nas.local".into(),
                port: 445,
                share: "share".into(),
                ..SmbConfig::default()
            }),
        );
        assert!(matches!(
            registry.open_remote_fs(&smb),
            Err(ProtocolError::PluginRequired {
                protocol: ProtocolKind::Smb,
                ref plugin_id,
                ..
            }) if plugin_id == "rtermx-plugin-smb"
        ));

        let s3 = ConnectionProfile::new(
            "s3-1",
            "S3",
            ConnectionConfig::S3(S3Config {
                bucket: "my-bucket".into(),
                region: "us-east-1".into(),
                ..S3Config::default()
            }),
        );
        assert!(matches!(
            registry.open_remote_fs(&s3),
            Err(ProtocolError::PluginRequired {
                protocol: ProtocolKind::S3,
                ref plugin_id,
                ..
            }) if plugin_id == "rtermx-plugin-s3"
        ));
        assert!(matches!(
            registry.open_shell_session(&s3, TerminalSize::default(), None),
            Err(ProtocolError::InvalidConfig(_))
        ));

        // Once a plugin provider is registered for S3, open_remote_fs succeeds seamlessly.
        let root = unique_temp_dir("stub-s3");
        registry.register_remote_fs_provider(Arc::new(StubS3Provider(root.clone())));
        let fs = registry.open_remote_fs(&s3).unwrap();
        fs.write_bytes("obj.txt", b"via-plugin").unwrap();
        assert_eq!(fs.read_bytes("obj.txt", 32).unwrap(), b"via-plugin");
        let _ = fs::remove_dir_all(&root);
    }
}
