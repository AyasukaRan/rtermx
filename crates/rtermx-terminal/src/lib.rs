//! Local PTY terminal session backed by `portable-pty` and `vt100`.

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rtermx_core::{
    LocalTerminalConfig, ProtocolError, ShellSession, TerminalSize, TerminalSnapshot,
};

const DEFAULT_SCROLLBACK_CAPACITY: usize = 2_000;

/// Callback invoked from the PTY reader thread whenever new terminal output is processed.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct PtyState {
    parser: vt100::Parser,
    exit_status: Option<String>,
}

/// Interactive local PTY session implementing [`ShellSession`].
pub struct LocalPtySession {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    state: Arc<Mutex<PtyState>>,
    alive: Arc<AtomicBool>,
    size: Mutex<TerminalSize>,
    shell_display: String,
}

impl LocalPtySession {
    /// Spawns a new local PTY session with the provided configuration, viewport size,
    /// and optional wake callback for UI redraw notifications.
    pub fn spawn(
        config: &LocalTerminalConfig,
        initial_size: TerminalSize,
        on_output: Option<WakeCallback>,
    ) -> Result<Self, ProtocolError> {
        let size = TerminalSize::clamped(initial_size.cols, initial_size.rows);
        let shell = resolve_shell(config);

        if let Some(dir) = &config.working_dir
            && !dir.is_dir()
        {
            return Err(ProtocolError::NotFound(format!(
                "working directory does not exist or is not a directory: {}",
                dir.display()
            )));
        }

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| ProtocolError::Io(format!("failed to open PTY: {err}")))?;

        let mut cmd = CommandBuilder::new(&shell);
        for arg in &config.args {
            cmd.arg(arg);
        }
        if let Some(dir) = &config.working_dir {
            cmd.cwd(dir);
        }
        cmd.env("TERM", "xterm-256color");
        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| ProtocolError::Io(format!("failed to spawn '{shell}': {err}")))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| ProtocolError::Io(format!("failed to clone PTY reader: {err}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| ProtocolError::Io(format!("failed to take PTY writer: {err}")))?;

        let rows_nz = NonZeroU16::new(size.rows).unwrap_or(vt100::Parser::DEFAULT_ROWS);
        let cols_nz = NonZeroU16::new(size.cols).unwrap_or(vt100::Parser::DEFAULT_COLS);

        let state = Arc::new(Mutex::new(PtyState {
            parser: vt100::Parser::new(rows_nz, cols_nz, DEFAULT_SCROLLBACK_CAPACITY),
            exit_status: None,
        }));
        let alive = Arc::new(AtomicBool::new(true));

        let reader_state = Arc::clone(&state);
        let reader_alive = Arc::clone(&alive);
        thread::Builder::new()
            .name("rtermx-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = reader_state.lock() {
                                guard.parser.process(&buf[..n]);
                            }
                            if let Some(cb) = &on_output {
                                cb();
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                reader_alive.store(false, Ordering::SeqCst);
                if let Ok(mut guard) = reader_state.lock()
                    && guard.exit_status.is_none()
                {
                    guard.exit_status = Some("closed".to_string());
                }
                if let Some(cb) = &on_output {
                    cb();
                }
            })
            .map_err(|err| {
                ProtocolError::Io(format!("failed to spawn PTY reader thread: {err}"))
            })?;

        Ok(Self {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(child),
            state,
            alive,
            size: Mutex::new(size),
            shell_display: shell,
        })
    }

    /// Returns the resolved shell command name/path.
    pub fn shell(&self) -> &str {
        &self.shell_display
    }

    /// Convenience helper to write UTF-8 text into the PTY.
    pub fn write_str(&self, text: &str) -> Result<(), ProtocolError> {
        self.write_bytes(text.as_bytes())
    }

    /// Clears the visible VT screen and scrollback buffer without restarting the shell.
    pub fn clear_screen(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.parser.process(b"\x1b[2J\x1b[3J\x1b[H");
            guard.parser.screen_mut().clear_scrollback();
        }
    }

    fn poll_child_exit(&self) {
        if let Ok(mut child) = self.child.lock()
            && let Ok(Some(status)) = child.try_wait()
        {
            self.alive.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = self.state.lock() {
                guard.exit_status = Some(status.to_string());
            }
        }
    }
}

impl ShellSession for LocalPtySession {
    fn write_bytes(&self, data: &[u8]) -> Result<(), ProtocolError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| ProtocolError::Other("PTY writer lock poisoned".into()))?;
        writer
            .write_all(data)
            .and_then(|()| writer.flush())
            .map_err(|err| ProtocolError::Io(format!("failed to write to PTY: {err}")))
    }

    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        if let Ok(mut current) = self.size.lock() {
            if *current == size {
                return Ok(());
            }
            *current = size;
        }

        if let Ok(master) = self.master.lock() {
            master
                .resize(PtySize {
                    rows: size.rows,
                    cols: size.cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|err| ProtocolError::Io(format!("failed to resize PTY: {err}")))?;
        }
        if let Ok(mut guard) = self.state.lock()
            && let (Some(rows), Some(cols)) =
                (NonZeroU16::new(size.rows), NonZeroU16::new(size.cols))
        {
            guard.parser.set_size(rows, cols);
        }
        Ok(())
    }

    fn snapshot(&self) -> TerminalSnapshot {
        self.poll_child_exit();
        let alive = self.alive.load(Ordering::SeqCst);
        match self.state.lock() {
            Ok(guard) => {
                let screen = guard.parser.screen();
                let (rows_nz, cols_nz) = screen.size();
                let rows = rows_nz.get();
                let cols = cols_nz.get();
                let lines: Vec<String> = screen.rows(0, cols).collect();
                let (cursor_row, cursor_col) = screen.cursor_position();
                TerminalSnapshot {
                    cols,
                    rows,
                    lines,
                    cursor_row,
                    cursor_col,
                    alive,
                    exit_status: guard.exit_status.clone(),
                }
            }
            Err(_) => TerminalSnapshot {
                cols: 80,
                rows: 24,
                lines: vec!["<terminal state unavailable>".to_string()],
                cursor_row: 0,
                cursor_col: 0,
                alive: false,
                exit_status: Some("lock poisoned".to_string()),
            },
        }
    }

    fn is_alive(&self) -> bool {
        self.poll_child_exit();
        self.alive.load(Ordering::SeqCst)
    }

    fn close(&self) -> Result<(), ProtocolError> {
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(mut guard) = self.state.lock()
            && guard.exit_status.is_none()
        {
            guard.exit_status = Some("terminated".to_string());
        }
        Ok(())
    }
}

impl Drop for LocalPtySession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Resolves the executable shell path for a [`LocalTerminalConfig`].
pub fn resolve_shell(config: &LocalTerminalConfig) -> String {
    if let Some(shell) = config
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return shell.to_string();
    }

    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_for_text(
        session: &LocalPtySession,
        needle: &str,
        timeout: Duration,
    ) -> TerminalSnapshot {
        let deadline = Instant::now() + timeout;
        loop {
            let snap = session.snapshot();
            if snap.lines.iter().any(|line| line.contains(needle)) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for '{needle}' in terminal output:\n{}",
                snap.lines.join("\n")
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn spawns_local_pty_executes_command_and_wakes_callback() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let cb: WakeCallback = Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
        });

        #[cfg(windows)]
        let cfg = LocalTerminalConfig {
            shell: Some("cmd.exe".into()),
            ..LocalTerminalConfig::default()
        };
        #[cfg(not(windows))]
        let cfg = LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            ..LocalTerminalConfig::default()
        };

        let session = LocalPtySession::spawn(&cfg, TerminalSize { cols: 80, rows: 24 }, Some(cb))
            .expect("spawn local pty");
        assert!(session.is_alive());

        session
            .write_str("echo RTERMX_PTY_MARKER_42\n")
            .expect("write command");
        let snap = wait_for_text(&session, "RTERMX_PTY_MARKER_42", Duration::from_secs(5));
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(wakes.load(Ordering::SeqCst) > 0);

        session
            .resize(TerminalSize {
                cols: 120,
                rows: 36,
            })
            .expect("resize pty");
        let resized = session.snapshot();
        assert_eq!(resized.cols, 120);
        assert_eq!(resized.rows, 36);

        session.clear_screen();
        let cleared = session.snapshot();
        assert!(
            cleared
                .lines
                .iter()
                .all(|line| !line.contains("RTERMX_PTY_MARKER_42"))
        );

        session.close().expect("close pty");
        assert!(!session.is_alive());
    }

    #[test]
    fn rejects_nonexistent_working_dir_and_missing_binary() {
        let bad_dir = LocalTerminalConfig {
            working_dir: Some(PathBuf::from("/nonexistent-rtermx-dir-xyz-999")),
            ..LocalTerminalConfig::default()
        };
        assert!(matches!(
            LocalPtySession::spawn(&bad_dir, TerminalSize::default(), None),
            Err(ProtocolError::NotFound(_))
        ));

        let bad_bin = LocalTerminalConfig {
            shell: Some("/nonexistent-rtermx-shell-binary-xyz".into()),
            ..LocalTerminalConfig::default()
        };
        assert!(matches!(
            LocalPtySession::spawn(&bad_bin, TerminalSize::default(), None),
            Err(ProtocolError::Io(_))
        ));
    }
}
