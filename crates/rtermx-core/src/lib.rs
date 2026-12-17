//! Core connection models, protocol types, URI parsing, unified session traits, and profile storage.

mod error;
mod protocol;
mod session;
mod store;

pub use error::{CoreError, ProtocolError};
pub use protocol::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProtocolKind, S3Config, SftpConfig,
    SmbConfig, SshAuth, SshConfig, parse_quick_uri,
};
pub use session::{FileEntry, FileKind, RemoteFs, ShellSession, TerminalSize, TerminalSnapshot};
pub use store::ProfileStore;
