use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rtermx_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProtocolError, ProtocolKind,
    ShellSession, TerminalSize, TerminalSnapshot, resolve_default_shell,
};
use rtermx_plugins::ShellProvider;
use rtermx_terminal::{TerminalEmulator, Vt100Emulator, WakeCallback};

struct PtyState {
    emulator: Box<dyn TerminalEmulator>,
    exit_status: Option<String>,
}

/// Interactive desktop local PTY session backed by `portable-pty` and a pluggable
/// [`TerminalEmulator`] (currently [`Vt100Emulator`]).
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
        let shell = resolve_default_shell(config);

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

        let state = Arc::new(Mutex::new(PtyState {
            emulator: Box::new(Vt100Emulator::new(size)),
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
                                guard.emulator.feed(&buf[..n]);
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
            guard.emulator.clear();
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
        if let Ok(mut guard) = self.state.lock() {
            guard.emulator.resize(size);
        }
        Ok(())
    }

    fn snapshot(&self) -> TerminalSnapshot {
        self.poll_child_exit();
        let alive = self.alive.load(Ordering::SeqCst);
        match self.state.lock() {
            Ok(guard) => guard.emulator.snapshot(alive, guard.exit_status.clone()),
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

/// Desktop [`ShellProvider`] registering [`LocalPtySession`] for [`ProtocolKind::LocalTerminal`].
#[derive(Debug, Default)]
pub struct LocalPtyShellProvider;

impl ShellProvider for LocalPtyShellProvider {
    fn provider_name(&self) -> &'static str {
        "desktop-local-pty"
    }

    fn supports_protocol(&self, kind: ProtocolKind) -> bool {
        kind == ProtocolKind::LocalTerminal
    }

    fn open_shell(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError> {
        match &profile.config {
            ConnectionConfig::LocalTerminal(cfg) => {
                let session = LocalPtySession::spawn(cfg, size, wake)?;
                Ok(Box::new(session))
            }
            other => Err(ProtocolError::InvalidConfig(format!(
                "LocalPtyShellProvider cannot handle {}",
                other.kind()
            ))),
        }
    }
}
