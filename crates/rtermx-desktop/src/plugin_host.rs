use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rtermx_core::{ConnectionProfile, FileEntry, ProtocolError, ProtocolKind, RemoteFs};
use rtermx_plugins::{
    FsBytesResult, FsCloseParams, FsConnectParams, FsConnectResult, FsEntriesResult, FsPathParams,
    FsReadParams, FsRenameParams, FsStatResult, FsWriteParams, HandshakeInfo, InstalledPlugin,
    MAX_RPC_LINE_BYTES, PLUGIN_API_VERSION, PluginCapability, PluginDownloader, PluginError,
    PluginManager, PluginRequest, PluginResponse, RemoteFsProvider, decode_bytes_base64,
    encode_bytes_base64, methods, read_bounded_line, rpc_error_to_protocol_error,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

const MAX_PLUGIN_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
const MAX_PLUGIN_STDERR_BYTES: usize = 8 * 1024;
const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_millis(150);

/// Desktop plugin downloader supporting `file://` local packages and `https://` downloads via
/// system `curl` (avoiding bundling heavy TLS/HTTP crates into the core desktop binary).
#[derive(Debug, Default)]
pub struct DesktopPluginDownloader;

impl PluginDownloader for DesktopPluginDownloader {
    fn download(&self, url: &str) -> Result<Vec<u8>, PluginError> {
        let trimmed = url.trim();
        if let Some(path_str) = trimmed.strip_prefix("file://") {
            let path = normalize_file_url_path(path_str);
            let bytes = fs::read(&path).map_err(|source| PluginError::Io { path, source })?;
            if bytes.len() > MAX_PLUGIN_DOWNLOAD_BYTES {
                return Err(PluginError::DownloadFailed {
                    url: trimmed.to_string(),
                    detail: format!(
                        "plugin artifact exceeds maximum size ({MAX_PLUGIN_DOWNLOAD_BYTES} bytes)"
                    ),
                });
            }
            return Ok(bytes);
        }

        if !trimmed.starts_with("https://") {
            return Err(PluginError::DownloadFailed {
                url: trimmed.to_string(),
                detail: "only 'https://' and 'file://' plugin URLs are permitted".to_string(),
            });
        }

        let output = Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "60",
                "--max-filesize",
                &MAX_PLUGIN_DOWNLOAD_BYTES.to_string(),
                trimmed,
            ])
            .output()
            .map_err(|err| PluginError::DownloadFailed {
                url: trimmed.to_string(),
                detail: format!("failed to execute curl: {err}"),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(PluginError::DownloadFailed {
                url: trimmed.to_string(),
                detail: if stderr.is_empty() {
                    format!("curl exited with {}", output.status)
                } else {
                    stderr
                },
            });
        }

        if output.stdout.len() > MAX_PLUGIN_DOWNLOAD_BYTES {
            return Err(PluginError::DownloadFailed {
                url: trimmed.to_string(),
                detail: "downloaded plugin exceeds maximum allowed size".to_string(),
            });
        }

        Ok(output.stdout)
    }
}

fn normalize_file_url_path(raw: &str) -> PathBuf {
    let stripped = raw.strip_prefix("localhost").unwrap_or(raw);
    if cfg!(windows) {
        let bytes = stripped.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return PathBuf::from(&stripped[1..]);
        }
    }
    Path::new(stripped).to_path_buf()
}

struct RpcChannel {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

/// Out-of-process [`RemoteFs`] client communicating with an installed plugin executable over
/// NDJSON JSON-RPC stdio pipes.
pub struct ProcessRemoteFs {
    plugin_id: String,
    protocol: ProtocolKind,
    root_path: String,
    session_id: String,
    next_id: AtomicU64,
    healthy: AtomicBool,
    stderr_tail: Arc<Mutex<String>>,
    channel: Mutex<RpcChannel>,
}

impl ProcessRemoteFs {
    /// Spawns a verified plugin binary, validates the `handshake` API version, protocols, and
    /// capabilities, and opens a remote filesystem session for `profile`.
    pub fn spawn_and_connect(
        plugin: &InstalledPlugin,
        profile: &ConnectionProfile,
    ) -> Result<Self, ProtocolError> {
        let mut child = Command::new(&plugin.entrypoint_path)
            .current_dir(&plugin.install_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| ProtocolError::PluginError {
                plugin_id: plugin.manifest.id.clone(),
                message: format!(
                    "failed to spawn plugin '{}': {err}",
                    plugin.entrypoint_path.display()
                ),
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ProtocolError::PluginError {
                plugin_id: plugin.manifest.id.clone(),
                message: "plugin stdin pipe unavailable".into(),
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProtocolError::PluginError {
                plugin_id: plugin.manifest.id.clone(),
                message: "plugin stdout pipe unavailable".into(),
            })?;

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            let _ = thread::Builder::new()
                .name("rtermx-plugin-stderr".to_string())
                .spawn(move || {
                    let mut buf = Vec::new();
                    let _ = stderr
                        .take(MAX_PLUGIN_STDERR_BYTES as u64)
                        .read_to_end(&mut buf);
                    let text = String::from_utf8_lossy(&buf).trim().to_string();
                    if !text.is_empty()
                        && let Ok(mut guard) = tail.lock()
                    {
                        *guard = text;
                    }
                });
        }

        let mut client = Self {
            plugin_id: plugin.manifest.id.clone(),
            protocol: profile.kind(),
            root_path: "/".to_string(),
            session_id: String::new(),
            next_id: AtomicU64::new(1),
            healthy: AtomicBool::new(true),
            stderr_tail,
            channel: Mutex::new(RpcChannel {
                child,
                stdin: Some(stdin),
                stdout: BufReader::new(stdout),
            }),
        };

        let handshake: HandshakeInfo = client.call(methods::HANDSHAKE, serde_json::json!({}))?;
        if handshake.api_version != PLUGIN_API_VERSION {
            return Err(ProtocolError::PluginError {
                plugin_id: client.plugin_id.clone(),
                message: format!(
                    "incompatible plugin API v{} (host requires v{PLUGIN_API_VERSION})",
                    handshake.api_version
                ),
            });
        }
        if !handshake.capabilities.contains(&PluginCapability::RemoteFs) {
            return Err(ProtocolError::PluginError {
                plugin_id: client.plugin_id.clone(),
                message: "plugin handshake does not advertise 'remote_fs' capability".into(),
            });
        }
        if !handshake.protocols.contains(&profile.kind()) {
            return Err(ProtocolError::PluginError {
                plugin_id: client.plugin_id.clone(),
                message: format!(
                    "plugin handshake does not support protocol {}",
                    profile.kind().display_name()
                ),
            });
        }

        let connected: FsConnectResult = client.call(
            methods::FS_CONNECT,
            serde_json::to_value(FsConnectParams {
                config: profile.config.clone(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        client.session_id = connected.session_id;
        client.protocol = connected.protocol;
        client.root_path = connected.root_path;
        Ok(client)
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    fn stderr_suffix(&self) -> String {
        // Give stderr drain thread a tiny chance to flush after sudden child exit.
        thread::sleep(Duration::from_millis(10));
        self.stderr_tail
            .lock()
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" (stderr: {s})"))
            .unwrap_or_default()
    }

    fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, ProtocolError> {
        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = PluginRequest {
            id: req_id,
            method: method.to_string(),
            params,
        };
        let encoded = serde_json::to_string(&req)
            .map_err(|err| ProtocolError::Other(format!("failed to encode RPC request: {err}")))?;

        let mut guard = self
            .channel
            .lock()
            .map_err(|_| ProtocolError::Other("plugin RPC lock poisoned".into()))?;

        let Some(stdin) = guard.stdin.as_mut() else {
            self.healthy.store(false, Ordering::Release);
            return Err(ProtocolError::PluginError {
                plugin_id: self.plugin_id.clone(),
                message: format!("plugin channel closed before '{method}'"),
            });
        };

        if let Err(err) = stdin
            .write_all(encoded.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
        {
            self.healthy.store(false, Ordering::Release);
            return Err(ProtocolError::PluginError {
                plugin_id: self.plugin_id.clone(),
                message: format!(
                    "failed to write RPC request '{method}': {err}{}",
                    self.stderr_suffix()
                ),
            });
        }

        let line = match read_bounded_line(&mut guard.stdout, MAX_RPC_LINE_BYTES, "<plugin-stdout>")
        {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.healthy.store(false, Ordering::Release);
                return Err(ProtocolError::PluginError {
                    plugin_id: self.plugin_id.clone(),
                    message: format!(
                        "plugin exited unexpectedly while handling '{method}'{}",
                        self.stderr_suffix()
                    ),
                });
            }
            Err(err) => {
                self.healthy.store(false, Ordering::Release);
                return Err(ProtocolError::PluginError {
                    plugin_id: self.plugin_id.clone(),
                    message: format!(
                        "failed to read RPC response for '{method}': {err}{}",
                        self.stderr_suffix()
                    ),
                });
            }
        };

        let resp: PluginResponse =
            serde_json::from_str(line.trim()).map_err(|err| ProtocolError::PluginError {
                plugin_id: self.plugin_id.clone(),
                message: format!("invalid JSON response from plugin for '{method}': {err}"),
            })?;

        if resp.id != req_id {
            return Err(ProtocolError::PluginError {
                plugin_id: self.plugin_id.clone(),
                message: format!("RPC id mismatch: expected {req_id}, got {}", resp.id),
            });
        }
        if let Some(err) = resp.error {
            return Err(rpc_error_to_protocol_error(&self.plugin_id, err));
        }

        let val = resp.result.ok_or_else(|| ProtocolError::PluginError {
            plugin_id: self.plugin_id.clone(),
            message: format!("missing result payload for '{method}'"),
        })?;

        serde_json::from_value(val).map_err(|err| ProtocolError::PluginError {
            plugin_id: self.plugin_id.clone(),
            message: format!("failed to decode result for '{method}': {err}"),
        })
    }
}

impl RemoteFs for ProcessRemoteFs {
    fn protocol(&self) -> ProtocolKind {
        self.protocol
    }

    fn root_path(&self) -> String {
        self.root_path.clone()
    }

    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError> {
        let res: FsEntriesResult = self.call(
            methods::FS_LIST_DIR,
            serde_json::to_value(FsPathParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(res.entries)
    }

    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError> {
        let res: FsStatResult = self.call(
            methods::FS_STAT,
            serde_json::to_value(FsPathParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(res.entry)
    }

    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError> {
        let res: FsBytesResult = self.call(
            methods::FS_READ_BYTES,
            serde_json::to_value(FsReadParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
                max_bytes,
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        decode_bytes_base64(&res.data_base64).map_err(|err| ProtocolError::PluginError {
            plugin_id: self.plugin_id.clone(),
            message: err.to_string(),
        })
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError> {
        let _: Value = self.call(
            methods::FS_WRITE_BYTES,
            serde_json::to_value(FsWriteParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
                data_base64: encode_bytes_base64(data),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(())
    }

    fn mkdir(&self, path: &str) -> Result<(), ProtocolError> {
        let _: Value = self.call(
            methods::FS_MKDIR,
            serde_json::to_value(FsPathParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), ProtocolError> {
        let _: Value = self.call(
            methods::FS_REMOVE,
            serde_json::to_value(FsPathParams {
                session_id: self.session_id.clone(),
                path: path.to_string(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
        let _: Value = self.call(
            methods::FS_RENAME,
            serde_json::to_value(FsRenameParams {
                session_id: self.session_id.clone(),
                from: from.to_string(),
                to: to.to_string(),
            })
            .map_err(|e| ProtocolError::Other(e.to_string()))?,
        )?;
        Ok(())
    }
}

impl Drop for ProcessRemoteFs {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.channel.lock() {
            // Send best-effort non-blocking shutdown requests and immediately drop stdin to
            // signal EOF, preventing Drop from ever deadlocking on a hung plugin process.
            if self.healthy.load(Ordering::Acquire)
                && let Some(mut stdin) = guard.stdin.take()
            {
                if !self.session_id.is_empty()
                    && let Ok(params) = serde_json::to_value(FsCloseParams {
                        session_id: self.session_id.clone(),
                    })
                {
                    let req = PluginRequest {
                        id: self.next_id.fetch_add(1, Ordering::Relaxed),
                        method: methods::FS_CLOSE.to_string(),
                        params,
                    };
                    if let Ok(line) = serde_json::to_string(&req) {
                        let _ = stdin.write_all(line.as_bytes());
                        let _ = stdin.write_all(b"\n");
                    }
                }
                let shutdown = PluginRequest {
                    id: self.next_id.fetch_add(1, Ordering::Relaxed),
                    method: methods::SHUTDOWN.to_string(),
                    params: serde_json::json!({}),
                };
                if let Ok(line) = serde_json::to_string(&shutdown) {
                    let _ = stdin.write_all(line.as_bytes());
                    let _ = stdin.write_all(b"\n");
                }
                let _ = stdin.flush();
                drop(stdin);
            } else {
                drop(guard.stdin.take());
            }

            let deadline = Instant::now() + SHUTDOWN_GRACE_PERIOD;
            loop {
                match guard.child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    _ => break,
                }
            }
            let _ = guard.child.kill();
            let _ = guard.child.wait();
        }
    }
}

/// Dynamic desktop [`RemoteFsProvider`] that looks up an installed, enabled, SHA-256 verified
/// plugin in [`PluginManager`] and spawns it lazily on demand.
pub struct ProcessPluginProvider {
    manager: Arc<Mutex<PluginManager>>,
}

impl ProcessPluginProvider {
    pub fn new(manager: Arc<Mutex<PluginManager>>) -> Self {
        Self { manager }
    }
}

impl RemoteFsProvider for ProcessPluginProvider {
    fn provider_name(&self) -> &'static str {
        "desktop-process-plugins"
    }

    fn supports_protocol(&self, kind: ProtocolKind) -> bool {
        if !kind.supports_filesystem() {
            return false;
        }
        self.manager.lock().ok().is_some_and(|mgr| {
            mgr.find_ready_plugin(kind, PluginCapability::RemoteFs)
                .is_some()
        })
    }

    fn open_remote_fs(
        &self,
        profile: &ConnectionProfile,
    ) -> Result<Box<dyn RemoteFs>, ProtocolError> {
        let verified_plugin = {
            let mgr = self
                .manager
                .lock()
                .map_err(|_| ProtocolError::Other("plugin manager lock poisoned".into()))?;
            let ready = mgr
                .find_ready_plugin(profile.kind(), PluginCapability::RemoteFs)
                .ok_or_else(|| ProtocolError::PluginRequired {
                    protocol: profile.kind(),
                    plugin_id: profile
                        .kind()
                        .official_plugin_id()
                        .unwrap_or("rtermx-plugin")
                        .to_string(),
                    endpoint: profile.endpoint_summary(),
                    summary: format!(
                        "Install and enable a {} plugin in Plugin Manager",
                        profile.kind().display_name()
                    ),
                })?;
            mgr.verify_before_spawn(&ready.manifest.id).map_err(|err| {
                ProtocolError::PluginError {
                    plugin_id: ready.manifest.id.clone(),
                    message: err.to_string(),
                }
            })?
        };

        let remote_fs = ProcessRemoteFs::spawn_and_connect(&verified_plugin, profile)?;
        Ok(Box::new(remote_fs))
    }
}
