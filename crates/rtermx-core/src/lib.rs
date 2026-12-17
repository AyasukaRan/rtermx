//! Platform-agnostic core models for `rtermx`:
//! connection profiles, protocol validation, URI parsing, unified session traits,
//! custom terminal launch planning (Ghostty / WezTerm / Alacritty / Kitty / custom),
//! and atomic TOML persistence.
//!
//! This crate intentionally has zero UI or desktop-PTY dependencies so desktop and future
//! mobile frontends can share the exact same domain layer.

mod error;
mod protocol;
mod session;
mod store;
mod terminal;

pub use error::{CoreError, ProtocolError};
pub use protocol::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProtocolKind, S3Config, SftpConfig,
    SmbConfig, SshAuth, SshConfig, parse_quick_uri,
};
pub use session::{FileEntry, FileKind, RemoteFs, ShellSession, TerminalSize, TerminalSnapshot};
pub use store::{AppSettings, ProfileStore, SettingsStore};
pub use terminal::{
    ExternalTerminalProfile, LaunchSpec, TerminalBackendKind, TerminalPreset, TerminalTarget,
    build_local_launch_spec, build_ssh_argv, build_ssh_launch_spec, builtin_terminal_presets,
    builtin_terminal_presets_for_os, resolve_default_shell, resolve_default_shell_for_os,
};
