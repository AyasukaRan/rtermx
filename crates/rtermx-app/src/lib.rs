//! GPU-accelerated desktop UI crate for `rtermx`, built on **GPUI**.

mod app;
mod form;
mod session_tab;
mod theme;

pub use app::{
    FocusedTarget, ProtocolFilter, RtermxApp, resolve_terminal_font_family,
    split_line_at_display_col,
};
pub use form::{ConnectionDraft, CustomTerminalDraft};
pub use session_tab::{FilePreview, TabKind, WorkspaceTab, format_bytes, parent_path_for_protocol};
pub use theme::ThemePalette;
