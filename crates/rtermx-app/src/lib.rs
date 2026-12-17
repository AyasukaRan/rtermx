//! Desktop UI crate for `rtermx`, built on `cpui`.

mod app;
mod form;
mod session_tab;

pub use app::{ProtocolFilter, RtermxApp, window_options};
pub use form::ConnectionDraft;
pub use session_tab::{FilePreview, TabKind, WorkspaceTab, format_bytes};
