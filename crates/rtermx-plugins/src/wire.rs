use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rtermx_core::{ConnectionConfig, FileEntry, ProtocolError, ProtocolKind, RemoteFs};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PLUGIN_API_VERSION, PluginCapability, PluginError};

/// Maximum single NDJSON RPC line length (16 MiB) accepted by host or plugin to prevent OOM.
pub const MAX_RPC_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Reads a single UTF-8 NDJSON line up to `max_bytes`, failing cleanly if exceeded.
pub fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    path_label: &str,
) -> Result<Option<String>, PluginError> {
    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    let read = reader
        .take(limit)
        .read_until(b'\n', &mut buf)
        .map_err(|source| PluginError::Io {
            path: path_label.into(),
            source,
        })?;
    if read == 0 {
        return Ok(None);
    }
    if buf.len() > max_bytes {
        return Err(PluginError::Rpc {
            code: "frame_too_large".to_string(),
            message: format!("RPC message exceeds maximum frame size of {max_bytes} bytes"),
        });
    }
    let text = String::from_utf8(buf).map_err(|err| PluginError::Rpc {
        code: "invalid_utf8".to_string(),
        message: err.to_string(),
    })?;
    Ok(Some(text))
}

/// Standard JSON-RPC method names spoken between `rtermx` host and out-of-process plugins.
pub mod methods {
    pub const HANDSHAKE: &str = "handshake";
    pub const SHUTDOWN: &str = "shutdown";
    pub const FS_CONNECT: &str = "fs.connect";
    pub const FS_LIST_DIR: &str = "fs.list_dir";
    pub const FS_STAT: &str = "fs.stat";
    pub const FS_READ_BYTES: &str = "fs.read_bytes";
    pub const FS_WRITE_BYTES: &str = "fs.write_bytes";
    pub const FS_MKDIR: &str = "fs.mkdir";
    pub const FS_REMOVE: &str = "fs.remove";
    pub const FS_RENAME: &str = "fs.rename";
    pub const FS_CLOSE: &str = "fs.close";
}

/// NDJSON request message sent from host to plugin over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Structured RPC error payload returned by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRpcError {
    pub code: String,
    pub message: String,
}

/// NDJSON response message returned from plugin to host over stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginResponse {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PluginRpcError>,
}

impl PluginResponse {
    pub fn ok(id: u64, result: impl Serialize) -> Self {
        match serde_json::to_value(result) {
            Ok(val) => Self {
                id,
                result: Some(val),
                error: None,
            },
            Err(err) => Self::err(id, "serialize_error", err.to_string()),
        }
    }

    pub fn err(id: u64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(PluginRpcError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }

    pub fn from_protocol_error(id: u64, err: ProtocolError) -> Self {
        let code = match &err {
            ProtocolError::InvalidConfig(_) => "invalid_config",
            ProtocolError::NotFound(_) => "not_found",
            ProtocolError::PermissionDenied(_) => "permission_denied",
            ProtocolError::Timeout(_) => "timeout",
            ProtocolError::Io(_) => "io",
            _ => "other",
        };
        Self::err(id, code, err.to_string())
    }
}

/// Maps a [`PluginRpcError`] back into a structured [`ProtocolError`].
pub fn rpc_error_to_protocol_error(plugin_id: &str, err: PluginRpcError) -> ProtocolError {
    match err.code.as_str() {
        "invalid_config" => ProtocolError::InvalidConfig(err.message),
        "not_found" => ProtocolError::NotFound(err.message),
        "permission_denied" => ProtocolError::PermissionDenied(err.message),
        "timeout" => ProtocolError::Timeout(err.message),
        "io" => ProtocolError::Io(err.message),
        _ => ProtocolError::PluginError {
            plugin_id: plugin_id.to_string(),
            message: format!("{} ({})", err.message, err.code),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeInfo {
    pub plugin_id: String,
    pub version: String,
    pub api_version: u32,
    pub protocols: Vec<ProtocolKind>,
    pub capabilities: Vec<PluginCapability>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsConnectParams {
    pub config: ConnectionConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsConnectResult {
    pub session_id: String,
    pub protocol: ProtocolKind,
    pub root_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsPathParams {
    pub session_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsReadParams {
    pub session_id: String,
    pub path: String,
    pub max_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsWriteParams {
    pub session_id: String,
    pub path: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsRenameParams {
    pub session_id: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsCloseParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntriesResult {
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsStatResult {
    pub entry: FileEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsBytesResult {
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkResult {
    pub ok: bool,
}

pub fn encode_bytes_base64(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

pub fn decode_bytes_base64(encoded: &str) -> Result<Vec<u8>, PluginError> {
    BASE64
        .decode(encoded.as_bytes())
        .map_err(|err| PluginError::Rpc {
            code: "invalid_base64".to_string(),
            message: err.to_string(),
        })
}

/// Plugin-side NDJSON RPC server loop for any `RemoteFs` plugin implementation.
///
/// Plugin authors (for `rtermx-plugin-sftp`, `rtermx-plugin-smb`, `rtermx-plugin-s3`, or custom
/// community plugins) only need to provide a `HandshakeInfo` and a connection factory closure;
/// this function handles all request framing, session tracking, base64 encoding, and shutdown.
pub fn serve_remote_fs_loop<R, W, F>(
    info: HandshakeInfo,
    mut reader: R,
    mut writer: W,
    mut connect: F,
) -> Result<(), PluginError>
where
    R: BufRead,
    W: Write,
    F: FnMut(ConnectionConfig) -> Result<Box<dyn RemoteFs>, ProtocolError>,
{
    let mut sessions: BTreeMap<String, Box<dyn RemoteFs>> = BTreeMap::new();
    let mut next_session_id: u64 = 1;

    while let Some(line) = read_bounded_line(&mut reader, MAX_RPC_LINE_BYTES, "<plugin-stdin>")? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: PluginRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                let resp = PluginResponse::err(0, "invalid_request", err.to_string());
                write_response(&mut writer, &resp)?;
                continue;
            }
        };

        let mut should_exit = false;
        let resp = match req.method.as_str() {
            methods::HANDSHAKE => {
                let mut handshake = info.clone();
                handshake.api_version = PLUGIN_API_VERSION;
                PluginResponse::ok(req.id, handshake)
            }
            methods::SHUTDOWN => {
                should_exit = true;
                sessions.clear();
                PluginResponse::ok(req.id, OkResult { ok: true })
            }
            methods::FS_CONNECT => match serde_json::from_value::<FsConnectParams>(req.params) {
                Ok(params) => match connect(params.config) {
                    Ok(fs) => {
                        let session_id = format!("sess-{next_session_id}");
                        next_session_id += 1;
                        let protocol = fs.protocol();
                        let root_path = fs.root_path();
                        sessions.insert(session_id.clone(), fs);
                        PluginResponse::ok(
                            req.id,
                            FsConnectResult {
                                session_id,
                                protocol,
                                root_path,
                            },
                        )
                    }
                    Err(err) => PluginResponse::from_protocol_error(req.id, err),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_LIST_DIR => match serde_json::from_value::<FsPathParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.list_dir(&params.path) {
                        Ok(entries) => PluginResponse::ok(req.id, FsEntriesResult { entries }),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_STAT => match serde_json::from_value::<FsPathParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.stat(&params.path) {
                        Ok(entry) => PluginResponse::ok(req.id, FsStatResult { entry }),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_READ_BYTES => match serde_json::from_value::<FsReadParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.read_bytes(&params.path, params.max_bytes) {
                        Ok(bytes) => PluginResponse::ok(
                            req.id,
                            FsBytesResult {
                                data_base64: encode_bytes_base64(&bytes),
                            },
                        ),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_WRITE_BYTES => match serde_json::from_value::<FsWriteParams>(req.params) {
                Ok(params) => match decode_bytes_base64(&params.data_base64) {
                    Ok(bytes) => match sessions.get(&params.session_id) {
                        Some(fs) => match fs.write_bytes(&params.path, &bytes) {
                            Ok(()) => PluginResponse::ok(req.id, OkResult { ok: true }),
                            Err(err) => PluginResponse::from_protocol_error(req.id, err),
                        },
                        None => PluginResponse::err(
                            req.id,
                            "unknown_session",
                            format!("unknown session '{}'", params.session_id),
                        ),
                    },
                    Err(err) => PluginResponse::err(req.id, "invalid_base64", err.to_string()),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_MKDIR => match serde_json::from_value::<FsPathParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.mkdir(&params.path) {
                        Ok(()) => PluginResponse::ok(req.id, OkResult { ok: true }),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_REMOVE => match serde_json::from_value::<FsPathParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.remove(&params.path) {
                        Ok(()) => PluginResponse::ok(req.id, OkResult { ok: true }),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_RENAME => match serde_json::from_value::<FsRenameParams>(req.params) {
                Ok(params) => match sessions.get(&params.session_id) {
                    Some(fs) => match fs.rename(&params.from, &params.to) {
                        Ok(()) => PluginResponse::ok(req.id, OkResult { ok: true }),
                        Err(err) => PluginResponse::from_protocol_error(req.id, err),
                    },
                    None => PluginResponse::err(
                        req.id,
                        "unknown_session",
                        format!("unknown session '{}'", params.session_id),
                    ),
                },
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            methods::FS_CLOSE => match serde_json::from_value::<FsCloseParams>(req.params) {
                Ok(params) => {
                    sessions.remove(&params.session_id);
                    PluginResponse::ok(req.id, OkResult { ok: true })
                }
                Err(err) => PluginResponse::err(req.id, "invalid_params", err.to_string()),
            },
            unknown => PluginResponse::err(
                req.id,
                "method_not_found",
                format!("unsupported plugin method '{unknown}'"),
            ),
        };

        write_response(&mut writer, &resp)?;
        if should_exit {
            break;
        }
    }

    Ok(())
}

fn write_response<W: Write>(writer: &mut W, resp: &PluginResponse) -> Result<(), PluginError> {
    let encoded = serde_json::to_string(resp)?;
    writer
        .write_all(encoded.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|source| PluginError::Io {
            path: "<plugin-stdout>".into(),
            source,
        })
}
