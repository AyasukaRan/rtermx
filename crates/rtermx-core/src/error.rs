use std::path::PathBuf;

use thiserror::Error;

use crate::ProtocolKind;

/// Domain errors for profile management, validation, URI parsing, and persistence.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation error: {0}")]
    Validation(String),

    #[error("duplicate connection profile id: {0}")]
    DuplicateId(String),

    #[error("connection profile not found: {0}")]
    ProfileNotFound(String),

    #[error("invalid connection URI: {0}")]
    InvalidUri(String),

    #[error("I/O error for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse configuration TOML: {0}")]
    TomlDeserialize(#[from] toml::de::Error),

    #[error("failed to serialize configuration TOML: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
}

/// Errors produced by terminal sessions, filesystem backends, and protocol connectors.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid protocol configuration: {0}")]
    InvalidConfig(String),

    #[error(
        "{protocol} transport for '{endpoint}' is not implemented yet (planned backend: {planned_backend})"
    )]
    NotYetImplemented {
        protocol: ProtocolKind,
        endpoint: String,
        planned_backend: &'static str,
    },

    #[error("I/O error: {0}")]
    Io(String),

    #[error("connection timed out: {0}")]
    Timeout(String),

    #[error("path or resource not found: {0}")]
    NotFound(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("{0}")]
    Other(String),
}
