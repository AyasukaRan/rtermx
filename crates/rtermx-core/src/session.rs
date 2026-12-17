use serde::{Deserialize, Serialize};

use crate::{ProtocolError, ProtocolKind};

/// File or object entry type for remote/local filesystem browsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    Share,
    Bucket,
}

impl FileKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "FILE",
            Self::Directory => "DIR",
            Self::Symlink => "LINK",
            Self::Share => "SHARE",
            Self::Bucket => "BUCKET",
        }
    }

    pub const fn is_container(self) -> bool {
        matches!(self, Self::Directory | Self::Share | Self::Bucket)
    }
}

/// Unified metadata entry returned by local, SFTP, SMB, and S3 filesystem backends (built-in or plugin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_epoch_secs: Option<u64>,
    #[serde(default)]
    pub readonly: bool,
}

/// Unified filesystem interface implemented by built-in `LocalFs` and on-demand storage plugins
/// (SFTP, SMB, S3).
pub trait RemoteFs: Send + Sync {
    fn protocol(&self) -> ProtocolKind;
    fn root_path(&self) -> String;
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError>;
    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError>;
    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError>;
    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError>;
    fn mkdir(&self, path: &str) -> Result<(), ProtocolError>;
    fn remove(&self, path: &str) -> Result<(), ProtocolError>;
    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError>;
}

/// Terminal viewport size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSize {
    pub const DEFAULT: Self = Self {
        cols: 100,
        rows: 28,
    };

    pub fn clamped(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.clamp(10, 500),
            rows: rows.clamp(4, 200),
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Immutable snapshot of a terminal emulator screen buffer for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<String>,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub alive: bool,
    pub exit_status: Option<String>,
}

/// Unified interactive shell interface for embedded Local PTY and SSH shell backends.
pub trait ShellSession: Send + Sync {
    fn write_bytes(&self, data: &[u8]) -> Result<(), ProtocolError>;
    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError>;
    fn snapshot(&self) -> TerminalSnapshot;
    fn is_alive(&self) -> bool;
    fn close(&self) -> Result<(), ProtocolError>;
}
