//! Platform-agnostic terminal emulator engine for `rtermx`.
//!
//! This crate intentionally excludes OS-specific PTY spawning (`portable-pty`) so it can be
//! reused across desktop (macOS/Linux/Windows) and future mobile (iOS/Android) clients,
//! and provides a clean [`TerminalEmulator`] trait boundary to support future engines such as
//! `libghostty-vt` alongside the default pure-Rust `vt100` backend.

use std::num::NonZeroU16;
use std::sync::Arc;

use rtermx_core::{
    LocalTerminalConfig, TerminalBackendKind, TerminalSize, TerminalSnapshot, resolve_default_shell,
};

/// Default scrollback history capacity (lines) for embedded terminal emulators.
pub const DEFAULT_SCROLLBACK_CAPACITY: usize = 2_000;

/// Callback invoked whenever new terminal output is processed so the UI can schedule a redraw.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Abstract embedded terminal emulator engine.
///
/// Today backed by [`Vt100Emulator`] (`vt100`); designed so alternative VT engines (such as
/// `libghostty-vt` or `alacritty_terminal`) can be plugged in behind the exact same interface.
pub trait TerminalEmulator: Send {
    fn backend_kind(&self) -> TerminalBackendKind;
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, size: TerminalSize);
    fn clear(&mut self);
    fn size(&self) -> TerminalSize;
    fn snapshot(&self, alive: bool, exit_status: Option<String>) -> TerminalSnapshot;
}

/// Pure-Rust VT100/xterm terminal emulator backed by `vt100`.
pub struct Vt100Emulator {
    parser: vt100::Parser,
    size: TerminalSize,
}

impl Vt100Emulator {
    pub fn new(initial_size: TerminalSize) -> Self {
        Self::with_scrollback(initial_size, DEFAULT_SCROLLBACK_CAPACITY)
    }

    pub fn with_scrollback(initial_size: TerminalSize, scrollback: usize) -> Self {
        let size = TerminalSize::clamped(initial_size.cols, initial_size.rows);
        let rows_nz = NonZeroU16::new(size.rows).unwrap_or(vt100::Parser::DEFAULT_ROWS);
        let cols_nz = NonZeroU16::new(size.cols).unwrap_or(vt100::Parser::DEFAULT_COLS);
        Self {
            parser: vt100::Parser::new(rows_nz, cols_nz, scrollback),
            size,
        }
    }
}

impl TerminalEmulator for Vt100Emulator {
    fn backend_kind(&self) -> TerminalBackendKind {
        TerminalBackendKind::Vt100
    }

    fn feed(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.process(bytes);
        }
    }

    fn resize(&mut self, size: TerminalSize) {
        let clamped = TerminalSize::clamped(size.cols, size.rows);
        if clamped == self.size {
            return;
        }
        self.size = clamped;
        if let (Some(rows), Some(cols)) =
            (NonZeroU16::new(clamped.rows), NonZeroU16::new(clamped.cols))
        {
            self.parser.set_size(rows, cols);
        }
    }

    fn clear(&mut self) {
        self.parser.process(b"\x1b[2J\x1b[3J\x1b[H");
        self.parser.screen_mut().clear_scrollback();
    }

    fn size(&self) -> TerminalSize {
        self.size
    }

    fn snapshot(&self, alive: bool, exit_status: Option<String>) -> TerminalSnapshot {
        let screen = self.parser.screen();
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
            exit_status,
        }
    }
}

/// Resolves the executable shell path for a [`LocalTerminalConfig`].
pub fn resolve_shell(config: &LocalTerminalConfig) -> String {
    resolve_default_shell(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vt100_emulator_processes_ansi_resize_and_clear() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 80, rows: 24 });
        assert_eq!(emu.backend_kind(), TerminalBackendKind::Vt100);

        emu.feed(b"\x1b[32mhello rtermx\x1b[0m\r\nline two");
        let snap = emu.snapshot(true, None);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(snap.lines[0].contains("hello rtermx"));
        assert!(snap.lines[1].contains("line two"));
        assert_eq!(snap.cursor_row, 1);
        assert_eq!(snap.cursor_col, 8);
        assert!(snap.alive);

        emu.resize(TerminalSize {
            cols: 120,
            rows: 40,
        });
        let resized = emu.snapshot(true, None);
        assert_eq!(resized.cols, 120);
        assert_eq!(resized.rows, 40);

        emu.clear();
        let cleared = emu.snapshot(false, Some("exited(0)".into()));
        assert!(cleared.lines.iter().all(|l| l.trim().is_empty()));
        assert!(!cleared.alive);
        assert_eq!(cleared.exit_status.as_deref(), Some("exited(0)"));
    }

    #[test]
    fn vt100_clamps_extreme_sizes() {
        let mut emu = Vt100Emulator::new(TerminalSize { cols: 1, rows: 1 });
        assert_eq!(emu.size(), TerminalSize { cols: 10, rows: 4 });
        emu.resize(TerminalSize {
            cols: 9999,
            rows: 9999,
        });
        assert_eq!(
            emu.size(),
            TerminalSize {
                cols: 500,
                rows: 200
            }
        );
    }
}
