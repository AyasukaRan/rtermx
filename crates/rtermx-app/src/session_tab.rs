use std::time::Duration;

use rtermx_core::{
    ConnectionProfile, FileEntry, LocalTerminalConfig, ProtocolKind, RemoteFs, ShellSession,
    TerminalSize,
};
use rtermx_desktop::LocalPtySession;
use rtermx_protocols::{LocalFs, ProbeReport, probe_connection};
use rtermx_terminal::WakeCallback;

const MAX_PREVIEW_BYTES: usize = 8 * 1024;

/// Active workspace session tab in the GPUI client.
pub struct WorkspaceTab {
    pub id: u64,
    pub title: String,
    pub kind: TabKind,
}

impl WorkspaceTab {
    pub fn protocol(&self) -> ProtocolKind {
        match &self.kind {
            TabKind::LocalTerminal { .. } => ProtocolKind::LocalTerminal,
            TabKind::FileBrowser { fs, .. } => fs.protocol(),
            TabKind::RemoteProfile { profile, .. } => profile.kind(),
            TabKind::TerminalsManager | TabKind::PluginsManager => ProtocolKind::LocalTerminal,
        }
    }
}

/// Concrete content hosted inside a [`WorkspaceTab`].
pub enum TabKind {
    LocalTerminal {
        config: LocalTerminalConfig,
        session: LocalPtySession,
        command_input: String,
    },
    /// Unified file browser tab for both built-in `LocalFs` and dynamically loaded
    /// SFTP / SMB / S3 plugin `RemoteFs` sessions.
    FileBrowser {
        badge_label: String,
        fs: Box<dyn RemoteFs>,
        current_path: String,
        entries: Vec<FileEntry>,
        selected_preview: Option<FilePreview>,
        last_error: Option<String>,
    },
    RemoteProfile {
        profile: ConnectionProfile,
        probe_report: Option<ProbeReport>,
        plugin_required_id: Option<String>,
        last_error: Option<String>,
    },
    TerminalsManager,
    PluginsManager,
}

/// Read-only preview of a selected file in a file browser tab.
#[derive(Debug, Clone)]
pub struct FilePreview {
    pub path: String,
    pub size: u64,
    pub body: String,
}

impl WorkspaceTab {
    pub fn open_local_terminal(
        id: u64,
        title: String,
        config: LocalTerminalConfig,
        wake: Option<WakeCallback>,
    ) -> Result<Self, String> {
        let session = LocalPtySession::spawn(&config, TerminalSize::DEFAULT, wake)
            .map_err(|err| err.to_string())?;
        Ok(Self {
            id,
            title,
            kind: TabKind::LocalTerminal {
                config,
                session,
                command_input: String::new(),
            },
        })
    }

    pub fn open_local_files(id: u64, fs: LocalFs) -> Self {
        Self::open_file_browser(
            id,
            "Local Files".to_string(),
            "LOCAL FS".to_string(),
            Box::new(fs),
        )
    }

    pub fn open_file_browser(
        id: u64,
        title: String,
        badge_label: String,
        fs: Box<dyn RemoteFs>,
    ) -> Self {
        let current_path = fs.root_path();
        let (entries, last_error) = match fs.list_dir(&current_path) {
            Ok(list) => (list, None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        Self {
            id,
            title,
            kind: TabKind::FileBrowser {
                badge_label,
                fs,
                current_path,
                entries,
                selected_preview: None,
                last_error,
            },
        }
    }

    pub fn open_remote_profile(
        id: u64,
        profile: ConnectionProfile,
        plugin_required_id: Option<String>,
    ) -> Self {
        let title = profile.name.clone();
        Self {
            id,
            title,
            kind: TabKind::RemoteProfile {
                profile,
                probe_report: None,
                plugin_required_id,
                last_error: None,
            },
        }
    }

    pub fn open_terminals_manager(id: u64) -> Self {
        Self {
            id,
            title: "Terminals".to_string(),
            kind: TabKind::TerminalsManager,
        }
    }

    pub fn open_plugins_manager(id: u64) -> Self {
        Self {
            id,
            title: "Plugins".to_string(),
            kind: TabKind::PluginsManager,
        }
    }

    /// Sends the current command line + newline to a local terminal session.
    pub fn send_terminal_command(&mut self) -> Result<(), String> {
        if let TabKind::LocalTerminal {
            session,
            command_input,
            ..
        } = &mut self.kind
        {
            let mut payload = std::mem::take(command_input);
            payload.push('\n');
            session.write_str(&payload).map_err(|err| err.to_string())
        } else {
            Ok(())
        }
    }

    /// Writes raw bytes directly to a live embedded terminal session (for direct keyboard typing).
    pub fn write_terminal_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            session.write_bytes(bytes).map_err(|err| err.to_string())
        } else {
            Ok(())
        }
    }

    /// Sends Ctrl+C (`0x03`) to a local terminal session.
    pub fn send_interrupt(&self) -> Result<(), String> {
        self.write_terminal_bytes(&[0x03])
    }

    /// Clears the screen of a local terminal session.
    pub fn clear_terminal(&self) {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            session.clear_screen();
        }
    }

    /// Restarts a local terminal session using its original configuration.
    pub fn restart_terminal(&mut self, wake: Option<WakeCallback>) -> Result<(), String> {
        if let TabKind::LocalTerminal {
            config, session, ..
        } = &mut self.kind
        {
            let _ = session.close();
            *session = LocalPtySession::spawn(config, TerminalSize::DEFAULT, wake)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// Resizes an embedded local PTY session if the viewport dimensions changed.
    pub fn resize_terminal(&self, size: TerminalSize) {
        if let TabKind::LocalTerminal { session, .. } = &self.kind {
            let _ = session.resize(size);
        }
    }

    /// Computes the protocol-aware parent directory for a file browser tab.
    pub fn parent_path(&self) -> Option<String> {
        if let TabKind::FileBrowser {
            fs, current_path, ..
        } = &self.kind
        {
            parent_path_for_protocol(fs.protocol(), current_path, &fs.root_path())
        } else {
            None
        }
    }

    /// Navigates a file browser tab (local or plugin-backed) to a directory path.
    pub fn navigate_dir(&mut self, next_path: String) -> Result<(), String> {
        if let TabKind::FileBrowser {
            fs,
            current_path,
            entries,
            selected_preview,
            last_error,
            ..
        } = &mut self.kind
        {
            match fs.list_dir(&next_path) {
                Ok(list) => {
                    *current_path = next_path;
                    *entries = list;
                    *selected_preview = None;
                    *last_error = None;
                    Ok(())
                }
                Err(err) => {
                    let msg = err.to_string();
                    *last_error = Some(msg.clone());
                    Err(msg)
                }
            }
        } else {
            Ok(())
        }
    }

    /// Previews a file in a file browser tab (local or plugin-backed).
    pub fn preview_file(&mut self, entry: &FileEntry) -> Result<(), String> {
        if let TabKind::FileBrowser {
            fs,
            selected_preview,
            last_error,
            ..
        } = &mut self.kind
        {
            match fs.read_bytes(&entry.path, MAX_PREVIEW_BYTES) {
                Ok(bytes) => {
                    let body = match String::from_utf8(bytes) {
                        Ok(text) => {
                            if entry.size as usize > MAX_PREVIEW_BYTES {
                                format!(
                                    "{text}\n\n... (truncated at {} bytes of {} total)",
                                    MAX_PREVIEW_BYTES, entry.size
                                )
                            } else {
                                text
                            }
                        }
                        Err(err) => format!(
                            "<binary file: {} bytes (first {} bytes are not valid UTF-8)>",
                            entry.size,
                            err.as_bytes().len()
                        ),
                    };
                    *selected_preview = Some(FilePreview {
                        path: entry.path.clone(),
                        size: entry.size,
                        body,
                    });
                    *last_error = None;
                    Ok(())
                }
                Err(err) => {
                    let msg = err.to_string();
                    *last_error = Some(msg.clone());
                    Err(msg)
                }
            }
        } else {
            Ok(())
        }
    }

    /// Runs a live TCP reachability probe for a remote profile tab.
    pub fn run_probe(&mut self) {
        if let TabKind::RemoteProfile {
            profile,
            probe_report,
            last_error,
            ..
        } = &mut self.kind
        {
            match probe_connection(profile, Duration::from_secs(2)) {
                Ok(report) => {
                    *probe_report = Some(report);
                    *last_error = None;
                }
                Err(err) => {
                    *probe_report = None;
                    *last_error = Some(err.to_string());
                }
            }
        }
    }
}

/// Computes a parent path respecting protocol semantics:
/// - `LocalTerminal` uses OS-native `LocalFs::parent_path`.
/// - Remote protocols (`Sftp`, `Smb`, `S3`) use POSIX `/` separators and preserve empty S3 roots.
pub fn parent_path_for_protocol(
    protocol: ProtocolKind,
    current_path: &str,
    root_path: &str,
) -> Option<String> {
    if protocol == ProtocolKind::LocalTerminal {
        return LocalFs::parent_path(current_path);
    }

    let normalized = current_path.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    let root_norm = root_path.replace('\\', "/");
    let root_trimmed = root_norm.trim_end_matches('/');

    if trimmed.is_empty() || trimmed == root_trimmed {
        return None;
    }

    let has_leading_slash = normalized.starts_with('/');
    match trimmed.rsplit_once('/') {
        Some(("", _)) => Some("/".to_string()),
        Some((parent, _)) => Some(parent.to_string()),
        None => {
            if has_leading_slash {
                Some("/".to_string())
            } else if root_trimmed.is_empty() {
                Some(String::new())
            } else {
                Some(root_path.to_string())
            }
        }
    }
}

/// Formats byte sizes into readable units (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
