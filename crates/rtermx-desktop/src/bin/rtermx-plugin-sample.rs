//! Reference out-of-process `rtermx` plugin executable speaking the NDJSON JSON-RPC v1 protocol.
//!
//! Used by integration tests and plugin developers to verify end-to-end on-demand installation,
//! SHA-256 verification, dynamic subprocess spawning, and `RemoteFs` operations without compiling
//! any heavy protocol SDK into the core `rtermx` binary.

use std::io;
use std::path::PathBuf;

use rtermx_core::{ConnectionConfig, FileEntry, ProtocolError, ProtocolKind, RemoteFs};
use rtermx_plugins::{HandshakeInfo, PLUGIN_API_VERSION, PluginCapability, serve_remote_fs_loop};
use rtermx_protocols::LocalFs;

struct TaggedLocalFs {
    protocol: ProtocolKind,
    inner: LocalFs,
}

impl RemoteFs for TaggedLocalFs {
    fn protocol(&self) -> ProtocolKind {
        self.protocol
    }

    fn root_path(&self) -> String {
        self.inner.root_path()
    }

    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError> {
        self.inner.list_dir(path)
    }

    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError> {
        self.inner.stat(path)
    }

    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError> {
        self.inner.read_bytes(path, max_bytes)
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError> {
        self.inner.write_bytes(path, data)
    }

    fn mkdir(&self, path: &str) -> Result<(), ProtocolError> {
        self.inner.mkdir(path)
    }

    fn remove(&self, path: &str) -> Result<(), ProtocolError> {
        self.inner.remove(path)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
        self.inner.rename(from, to)
    }
}

fn main() {
    let info = HandshakeInfo {
        plugin_id: "rtermx-plugin-sample".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        api_version: PLUGIN_API_VERSION,
        protocols: vec![ProtocolKind::Sftp, ProtocolKind::Smb, ProtocolKind::S3],
        capabilities: vec![PluginCapability::RemoteFs],
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let result = serve_remote_fs_loop(info, stdin.lock(), stdout.lock(), |config| {
        let root = std::env::var_os("RTERMX_SAMPLE_PLUGIN_ROOT")
            .map(PathBuf::from)
            .or_else(|| {
                // Allow passing a local folder via S3 prefix / SFTP remote_path in dev testing.
                match &config {
                    ConnectionConfig::Sftp(c) if PathBuf::from(&c.remote_path).is_dir() => {
                        Some(PathBuf::from(&c.remote_path))
                    }
                    ConnectionConfig::Smb(c) if PathBuf::from(&c.remote_path).is_dir() => {
                        Some(PathBuf::from(&c.remote_path))
                    }
                    ConnectionConfig::S3(c) if PathBuf::from(&c.prefix).is_dir() => {
                        Some(PathBuf::from(&c.prefix))
                    }
                    _ => None,
                }
            })
            .unwrap_or_else(std::env::temp_dir);

        Ok(Box::new(TaggedLocalFs {
            protocol: config.kind(),
            inner: LocalFs::new(root),
        }))
    });

    if let Err(err) = result {
        eprintln!("rtermx-plugin-sample error: {err}");
        std::process::exit(1);
    }
}
