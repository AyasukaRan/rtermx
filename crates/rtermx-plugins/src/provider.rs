use std::sync::Arc;

use rtermx_core::{
    ConnectionProfile, ProtocolError, ProtocolKind, RemoteFs, ShellSession, TerminalSize,
};

/// Pluggable backend provider for remote filesystem protocols (e.g. out-of-process SFTP/SMB/S3
/// plugins on desktop, or future native mobile providers).
pub trait RemoteFsProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn supports_protocol(&self, kind: ProtocolKind) -> bool;
    fn open_remote_fs(
        &self,
        profile: &ConnectionProfile,
    ) -> Result<Box<dyn RemoteFs>, ProtocolError>;
}

/// Pluggable backend provider for interactive shell protocols (e.g. desktop `portable-pty` local
/// shells, future `russh` SSH sessions, or plugin-provided shells).
pub trait ShellProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn supports_protocol(&self, kind: ProtocolKind) -> bool;
    fn open_shell(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError>;
}
