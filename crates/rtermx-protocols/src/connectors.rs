use rtermx_core::{
    ConnectionConfig, ConnectionProfile, ProtocolError, ProtocolKind, RemoteFs, ShellSession,
    TerminalSize,
};
use rtermx_terminal::{LocalPtySession, WakeCallback};

/// Implementation readiness of each protocol backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendStatus {
    /// Fully usable in the current build.
    Ready,
    /// Config modeling, validation, URI parsing, and TCP probing are implemented;
    /// full protocol transport is scheduled next.
    Planned {
        planned_crate: &'static str,
        summary: &'static str,
    },
}

/// Metadata describing a protocol supported by `rtermx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolDescriptor {
    pub kind: ProtocolKind,
    pub status: BackendStatus,
}

/// Returns the capability & implementation status descriptor for a protocol.
pub const fn describe_protocol(kind: ProtocolKind) -> ProtocolDescriptor {
    let status = match kind {
        ProtocolKind::LocalTerminal => BackendStatus::Ready,
        ProtocolKind::Ssh => BackendStatus::Planned {
            planned_crate: "russh",
            summary: "Pure-Rust async SSH2 shell, key/agent auth, port forwarding & jump host",
        },
        ProtocolKind::Sftp => BackendStatus::Planned {
            planned_crate: "russh-sftp",
            summary: "SFTP v3 subsystem over SSH with dual-pane browse & resumable transfer",
        },
        ProtocolKind::Smb => BackendStatus::Planned {
            planned_crate: "smb",
            summary: "Pure-Rust SMB2/SMB3 share browsing, auth & file transfer",
        },
        ProtocolKind::S3 => BackendStatus::Planned {
            planned_crate: "opendal (services-s3)",
            summary: "S3 & S3-compatible (MinIO/R2/OSS) bucket browsing and object transfer",
        },
    };
    ProtocolDescriptor { kind, status }
}

/// Opens an interactive shell session for a validated [`ConnectionProfile`].
pub fn open_shell_session(
    profile: &ConnectionProfile,
    size: TerminalSize,
    wake: Option<WakeCallback>,
) -> Result<Box<dyn ShellSession>, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    match &profile.config {
        ConnectionConfig::LocalTerminal(cfg) => {
            let session = LocalPtySession::spawn(cfg, size, wake)?;
            Ok(Box::new(session))
        }
        ConnectionConfig::Ssh(_) => Err(ProtocolError::NotYetImplemented {
            protocol: ProtocolKind::Ssh,
            endpoint: profile.endpoint_summary(),
            planned_backend: "russh",
        }),
        other => Err(ProtocolError::InvalidConfig(format!(
            "{} does not provide an interactive shell session",
            other.kind()
        ))),
    }
}

/// Opens a remote filesystem backend for a validated [`ConnectionProfile`].
pub fn open_remote_fs(profile: &ConnectionProfile) -> Result<Box<dyn RemoteFs>, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    match &profile.config {
        ConnectionConfig::Sftp(_) => Err(ProtocolError::NotYetImplemented {
            protocol: ProtocolKind::Sftp,
            endpoint: profile.endpoint_summary(),
            planned_backend: "russh-sftp",
        }),
        ConnectionConfig::Smb(_) => Err(ProtocolError::NotYetImplemented {
            protocol: ProtocolKind::Smb,
            endpoint: profile.endpoint_summary(),
            planned_backend: "smb",
        }),
        ConnectionConfig::S3(_) => Err(ProtocolError::NotYetImplemented {
            protocol: ProtocolKind::S3,
            endpoint: profile.endpoint_summary(),
            planned_backend: "opendal (services-s3)",
        }),
        other => Err(ProtocolError::InvalidConfig(format!(
            "{} is not a remote filesystem protocol",
            other.kind()
        ))),
    }
}
