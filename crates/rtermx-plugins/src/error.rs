use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by plugin discovery, validation, on-demand installation, and RPC dispatch.
#[derive(Debug, Error)]
pub enum PluginError {
    #[error("invalid plugin manifest: {0}")]
    InvalidManifest(String),

    #[error("plugin not found in catalog or installed directory: {0}")]
    NotFound(String),

    #[error("plugin '{0}' is installed but disabled")]
    Disabled(String),

    #[error("no plugin binary available for target '{target}' in catalog entry '{plugin_id}'")]
    TargetUnsupported { plugin_id: String, target: String },

    #[error(
        "plugin '{plugin_id}' API version {found} is incompatible with host API version {expected}"
    )]
    IncompatibleApi {
        plugin_id: String,
        found: u32,
        expected: u32,
    },

    #[error("checksum mismatch for plugin '{plugin_id}': expected {expected}, got {actual}")]
    ChecksumMismatch {
        plugin_id: String,
        expected: String,
        actual: String,
    },

    #[error("unsafe plugin path rejected: {0}")]
    UnsafePath(String),

    #[error("download failed for '{url}': {detail}")]
    DownloadFailed { url: String, detail: String },

    #[error("plugin RPC error ({code}): {message}")]
    Rpc { code: String, message: String },

    #[error("I/O error for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("TOML parse error: {0}")]
    TomlDeserialize(#[from] toml::de::Error),

    #[error("TOML serialize error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}
