use gpui::{Rgba, rgb};
use rtermx_core::ProtocolKind;

/// Visual theme palette for the GPUI desktop workspace.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_window: Rgba,
    pub bg_surface: Rgba,
    pub bg_surface_alt: Rgba,
    pub bg_elevated: Rgba,
    pub bg_input: Rgba,
    pub bg_terminal: Rgba,
    pub border: Rgba,
    pub border_focus: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_terminal: Rgba,
    pub text_on_accent: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub neutral_soft: Rgba,
}

impl ThemePalette {
    pub fn dark() -> Self {
        Self {
            bg_window: rgb(0x0d1117),
            bg_surface: rgb(0x161b22),
            bg_surface_alt: rgb(0x1c2128),
            bg_elevated: rgb(0x21262d),
            bg_input: rgb(0x0d1117),
            bg_terminal: rgb(0x0a0e14),
            border: rgb(0x30363d),
            border_focus: rgb(0x58a6ff),
            text_primary: rgb(0xe6edf3),
            text_secondary: rgb(0xb1bac4),
            text_muted: rgb(0x8b949e),
            text_terminal: rgb(0xd9e6f2),
            text_on_accent: rgb(0xffffff),
            accent: rgb(0x2f81f7),
            accent_soft: rgb(0x162b4a),
            success: rgb(0x3fb950),
            success_soft: rgb(0x122f1d),
            warning: rgb(0xd29922),
            warning_soft: rgb(0x33270d),
            danger: rgb(0xf85149),
            danger_soft: rgb(0x3d1717),
            neutral_soft: rgb(0x262c36),
        }
    }

    pub fn light() -> Self {
        Self {
            bg_window: rgb(0xf6f8fa),
            bg_surface: rgb(0xffffff),
            bg_surface_alt: rgb(0xf0f3f6),
            bg_elevated: rgb(0xeaeef2),
            bg_input: rgb(0xffffff),
            bg_terminal: rgb(0x0f1419),
            border: rgb(0xd0d7de),
            border_focus: rgb(0x0969da),
            text_primary: rgb(0x1f2328),
            text_secondary: rgb(0x424a53),
            text_muted: rgb(0x656d76),
            text_terminal: rgb(0xe6edf3),
            text_on_accent: rgb(0xffffff),
            accent: rgb(0x0969da),
            accent_soft: rgb(0xddf4ff),
            success: rgb(0x1a7f37),
            success_soft: rgb(0xdafbe1),
            warning: rgb(0x9a6700),
            warning_soft: rgb(0xfff8c5),
            danger: rgb(0xcf222e),
            danger_soft: rgb(0xffebe9),
            neutral_soft: rgb(0xeaeef2),
        }
    }

    pub fn for_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Returns `(background, foreground)` colors for a protocol badge.
    pub fn protocol_badge(&self, kind: ProtocolKind) -> (Rgba, Rgba) {
        match kind {
            ProtocolKind::LocalTerminal => (self.success_soft, self.success),
            ProtocolKind::Ssh => (self.accent_soft, self.accent),
            ProtocolKind::Sftp => (self.warning_soft, self.warning),
            ProtocolKind::Smb => (self.neutral_soft, self.text_secondary),
            ProtocolKind::S3 => (self.danger_soft, self.danger),
        }
    }
}
