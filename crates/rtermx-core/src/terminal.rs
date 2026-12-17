use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{CoreError, LocalTerminalConfig, SshAuth, SshConfig};

/// Embedded terminal emulator backend engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalBackendKind {
    /// Pure-Rust `vt100` emulator (mobile & desktop safe, active today).
    #[default]
    Vt100,
    /// Future `libghostty-vt` native VT engine integration.
    GhosttyVt,
}

impl TerminalBackendKind {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Vt100 => "Built-in VT100 (Rust)",
            Self::GhosttyVt => "libghostty-vt (Planned)",
        }
    }
}

/// Selects where a Local Terminal or SSH session should open.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TerminalTarget {
    /// Render inside `rtermx`'s built-in GPUI terminal tab.
    #[default]
    Embedded,
    /// Launch in a configured local external / custom terminal emulator (e.g. `ghostty`, `wezterm`,
    /// `alacritty`, `kitty`, or a user-defined custom terminal ID).
    External { terminal_id: String },
}

impl TerminalTarget {
    pub fn external(terminal_id: impl Into<String>) -> Self {
        Self::External {
            terminal_id: terminal_id.into(),
        }
    }

    pub fn is_embedded(&self) -> bool {
        matches!(self, Self::Embedded)
    }

    pub fn external_id(&self) -> Option<&str> {
        match self {
            Self::Embedded => None,
            Self::External { terminal_id } => Some(terminal_id.as_str()),
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if let Self::External { terminal_id } = self {
            let id = terminal_id.trim();
            if id.is_empty() || id != terminal_id {
                return Err(CoreError::Validation(
                    "external terminal_id cannot be empty or have surrounding whitespace".into(),
                ));
            }
            if id == "." || id == ".." || id.contains("..") {
                return Err(CoreError::Validation(format!(
                    "external terminal_id '{id}' contains disallowed traversal sequence"
                )));
            }
            if !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(CoreError::Validation(format!(
                    "external terminal_id '{id}' may only contain ASCII letters, digits, '-', '_', '.'"
                )));
            }
        }
        Ok(())
    }
}

/// Known local terminal emulator presets plus arbitrary `Custom` user terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalPreset {
    Ghostty,
    WezTerm,
    Alacritty,
    Kitty,
    ITerm2,
    AppleTerminal,
    WindowsTerminal,
    Konsole,
    GnomeTerminal,
    Foot,
    #[default]
    Custom,
}

impl TerminalPreset {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Ghostty => "Ghostty",
            Self::WezTerm => "WezTerm",
            Self::Alacritty => "Alacritty",
            Self::Kitty => "Kitty",
            Self::ITerm2 => "iTerm2",
            Self::AppleTerminal => "macOS Terminal",
            Self::WindowsTerminal => "Windows Terminal",
            Self::Konsole => "Konsole",
            Self::GnomeTerminal => "GNOME Terminal",
            Self::Foot => "Foot",
            Self::Custom => "Custom",
        }
    }
}

/// Configuration for a local external or custom terminal emulator (such as Ghostty).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalTerminalProfile {
    /// Stable identifier referenced by [`TerminalTarget::External`], e.g. `"ghostty"`.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    #[serde(default)]
    pub preset: TerminalPreset,
    /// Executable path or command name (e.g. `open`, `/Applications/Ghostty.app/Contents/MacOS/ghostty`, `ghostty`, `wt`).
    pub program: String,
    /// Fixed arguments always placed before dynamic flags (e.g. `["-na", "Ghostty", "--args"]` on macOS).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_args: Vec<String>,
    /// Optional argument template(s) for setting working directory, supporting `{cwd}`.
    /// Examples: `["--working-directory={cwd}"]` (Ghostty) or `["--working-directory", "{cwd}"]` (Alacritty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_dir_args: Vec<String>,
    /// Optional argument template(s) for setting window title, supporting `{title}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_args: Vec<String>,
    /// Flag(s) inserted immediately before the spawned command & its arguments (e.g. `["-e"]` or `["--"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec_args: Vec<String>,
    /// Optional macOS `.app` bundle names or paths to probe during auto-detection (e.g. `"Ghostty.app"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_bundle: Option<String>,
    /// Extra environment variables injected when launching this terminal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Whether this entry originates from built-in OS presets rather than user customization.
    #[serde(default)]
    pub builtin: bool,
}

impl ExternalTerminalProfile {
    /// Validates required fields and identifier safety.
    pub fn validate(&self) -> Result<(), CoreError> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err(CoreError::Validation(
                "custom terminal id cannot be empty".into(),
            ));
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(CoreError::Validation(format!(
                "custom terminal id '{id}' may only contain ASCII letters, digits, '-', '_', '.'"
            )));
        }
        if self.name.trim().is_empty() {
            return Err(CoreError::Validation(
                "custom terminal name cannot be empty".into(),
            ));
        }
        if self.program.trim().is_empty() {
            return Err(CoreError::Validation(
                "custom terminal executable program cannot be empty".into(),
            ));
        }
        Ok(())
    }

    /// Creates a new custom user-defined terminal profile.
    pub fn custom(
        id: impl Into<String>,
        name: impl Into<String>,
        program: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            preset: TerminalPreset::Custom,
            program: program.into(),
            base_args: Vec::new(),
            working_dir_args: Vec::new(),
            title_args: Vec::new(),
            exec_args: vec!["-e".to_string()],
            app_bundle: None,
            env: BTreeMap::new(),
            builtin: false,
        }
    }
}

/// Deterministic, OS-ready launch specification built from an [`ExternalTerminalProfile`]
/// and either a [`LocalTerminalConfig`] or [`SshConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
}

impl LaunchSpec {
    /// Returns a readable shell-quoted command preview for UI display and diagnostics.
    pub fn display_command(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(shell_quote(&self.program));
        for arg in &self.args {
            parts.push(shell_quote(arg));
        }
        parts.join(" ")
    }
}

/// Returns built-in external terminal presets tailored for the current operating system.
pub fn builtin_terminal_presets() -> Vec<ExternalTerminalProfile> {
    builtin_terminal_presets_for_os(std::env::consts::OS)
}

/// Returns built-in external terminal presets for a specific OS (`"macos"`, `"linux"`, `"windows"`).
pub fn builtin_terminal_presets_for_os(os: &str) -> Vec<ExternalTerminalProfile> {
    match os {
        "macos" => vec![
            ExternalTerminalProfile {
                id: "ghostty".to_string(),
                name: "Ghostty".to_string(),
                preset: TerminalPreset::Ghostty,
                program: "open".to_string(),
                base_args: vec![
                    "-na".to_string(),
                    "Ghostty".to_string(),
                    "--args".to_string(),
                ],
                working_dir_args: vec!["--working-directory={cwd}".to_string()],
                title_args: vec!["--title={title}".to_string()],
                exec_args: vec!["-e".to_string()],
                app_bundle: Some("Ghostty.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "wezterm".to_string(),
                name: "WezTerm".to_string(),
                preset: TerminalPreset::WezTerm,
                program: "wezterm".to_string(),
                base_args: vec!["start".to_string()],
                working_dir_args: vec!["--cwd".to_string(), "{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: vec!["--".to_string()],
                app_bundle: Some("WezTerm.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "alacritty".to_string(),
                name: "Alacritty".to_string(),
                preset: TerminalPreset::Alacritty,
                program: "alacritty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["-e".to_string()],
                app_bundle: Some("Alacritty.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "kitty".to_string(),
                name: "Kitty".to_string(),
                preset: TerminalPreset::Kitty,
                program: "kitty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--directory".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["--".to_string()],
                app_bundle: Some("kitty.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "iterm2".to_string(),
                name: "iTerm2".to_string(),
                preset: TerminalPreset::ITerm2,
                program: "open".to_string(),
                base_args: vec!["-a".to_string(), "iTerm".to_string()],
                working_dir_args: vec!["{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: Vec::new(),
                app_bundle: Some("iTerm.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "apple-terminal".to_string(),
                name: "macOS Terminal".to_string(),
                preset: TerminalPreset::AppleTerminal,
                program: "open".to_string(),
                base_args: vec!["-a".to_string(), "Terminal".to_string()],
                working_dir_args: vec!["{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: Vec::new(),
                app_bundle: Some("Terminal.app".to_string()),
                env: BTreeMap::new(),
                builtin: true,
            },
        ],
        "windows" => vec![
            ExternalTerminalProfile {
                id: "windows-terminal".to_string(),
                name: "Windows Terminal".to_string(),
                preset: TerminalPreset::WindowsTerminal,
                program: "wt".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["-d".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "wezterm".to_string(),
                name: "WezTerm".to_string(),
                preset: TerminalPreset::WezTerm,
                program: "wezterm".to_string(),
                base_args: vec!["start".to_string()],
                working_dir_args: vec!["--cwd".to_string(), "{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "alacritty".to_string(),
                name: "Alacritty".to_string(),
                preset: TerminalPreset::Alacritty,
                program: "alacritty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["-e".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
        ],
        _ => vec![
            ExternalTerminalProfile {
                id: "ghostty".to_string(),
                name: "Ghostty".to_string(),
                preset: TerminalPreset::Ghostty,
                program: "ghostty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory={cwd}".to_string()],
                title_args: vec!["--title={title}".to_string()],
                exec_args: vec!["-e".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "wezterm".to_string(),
                name: "WezTerm".to_string(),
                preset: TerminalPreset::WezTerm,
                program: "wezterm".to_string(),
                base_args: vec!["start".to_string()],
                working_dir_args: vec!["--cwd".to_string(), "{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "alacritty".to_string(),
                name: "Alacritty".to_string(),
                preset: TerminalPreset::Alacritty,
                program: "alacritty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["-e".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "kitty".to_string(),
                name: "Kitty".to_string(),
                preset: TerminalPreset::Kitty,
                program: "kitty".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--directory".to_string(), "{cwd}".to_string()],
                title_args: vec!["--title".to_string(), "{title}".to_string()],
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "foot".to_string(),
                name: "Foot".to_string(),
                preset: TerminalPreset::Foot,
                program: "foot".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory={cwd}".to_string()],
                title_args: vec!["--title={title}".to_string()],
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "konsole".to_string(),
                name: "Konsole".to_string(),
                preset: TerminalPreset::Konsole,
                program: "konsole".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--workdir".to_string(), "{cwd}".to_string()],
                title_args: Vec::new(),
                exec_args: vec!["-e".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
            ExternalTerminalProfile {
                id: "gnome-terminal".to_string(),
                name: "GNOME Terminal".to_string(),
                preset: TerminalPreset::GnomeTerminal,
                program: "gnome-terminal".to_string(),
                base_args: Vec::new(),
                working_dir_args: vec!["--working-directory={cwd}".to_string()],
                title_args: vec!["--title={title}".to_string()],
                exec_args: vec!["--".to_string()],
                app_bundle: None,
                env: BTreeMap::new(),
                builtin: true,
            },
        ],
    }
}

/// Resolves the default shell binary for a [`LocalTerminalConfig`] on the current OS.
pub fn resolve_default_shell(config: &LocalTerminalConfig) -> String {
    resolve_default_shell_for_os(config, std::env::consts::OS)
}

/// Resolves the default shell binary for a [`LocalTerminalConfig`] for a specific OS.
pub fn resolve_default_shell_for_os(config: &LocalTerminalConfig, os: &str) -> String {
    if let Some(shell) = config
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return shell.to_string();
    }

    if os == "windows" {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string())
    }
}

/// Builds a [`LaunchSpec`] to launch a [`LocalTerminalConfig`] inside an external/custom terminal
/// (such as Ghostty, WezTerm, Alacritty, Kitty, or a user-defined terminal).
pub fn build_local_launch_spec(
    terminal: &ExternalTerminalProfile,
    config: &LocalTerminalConfig,
    title: Option<&str>,
) -> Result<LaunchSpec, CoreError> {
    terminal.validate()?;
    if let Some(shell) = &config.shell
        && shell.trim().is_empty()
    {
        return Err(CoreError::Validation(
            "local terminal shell override cannot be blank".into(),
        ));
    }

    let mut args = terminal.base_args.clone();
    let cwd_text = config
        .working_dir
        .as_ref()
        .map(|dir| dir.display().to_string());

    if let Some(cwd) = &cwd_text {
        for tmpl in &terminal.working_dir_args {
            args.push(tmpl.replace("{cwd}", cwd));
        }
    }

    if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
        for tmpl in &terminal.title_args {
            args.push(tmpl.replace("{title}", title));
        }
    }

    let mut env = terminal.env.clone();
    env.extend(config.env.clone());

    // Ghostty supports `--env=KEY=VALUE` directly, ensuring env vars survive macOS `open -na`.
    if terminal.preset == TerminalPreset::Ghostty {
        for (key, value) in &env {
            args.push(format!("--env={key}={value}"));
        }
    }

    // Only pass an explicit command if the profile specifies a custom shell or args;
    // otherwise let the external terminal (e.g. Ghostty) spawn its own configured login shell.
    let explicit_shell = config
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if explicit_shell.is_some() || !config.args.is_empty() {
        let shell = resolve_default_shell(config);
        if supports_direct_exec(terminal) {
            args.extend(terminal.exec_args.iter().cloned());
            args.push(shell);
            args.extend(config.args.iter().cloned());
        }
    }

    // macOS `open -na <App> --args` should omit trailing `--args` when no app args follow.
    if args.last().is_some_and(|a| a == "--args") {
        args.pop();
    }

    Ok(LaunchSpec {
        program: terminal.program.clone(),
        args,
        working_dir: config.working_dir.clone(),
        env,
    })
}

/// Builds a [`LaunchSpec`] to hand off an [`SshConfig`] directly to an external/custom terminal
/// (e.g., launching `ssh -p 2222 user@host` inside Ghostty).
pub fn build_ssh_launch_spec(
    terminal: &ExternalTerminalProfile,
    config: &SshConfig,
    title: Option<&str>,
) -> Result<LaunchSpec, CoreError> {
    terminal.validate()?;
    crate::ConnectionConfig::Ssh(config.clone()).validate()?;

    let ssh_argv = build_ssh_argv(config);
    if !supports_direct_exec(terminal) {
        return Err(CoreError::Validation(format!(
            "terminal '{}' does not support direct command execution (-e / --); configure exec_args or choose Ghostty/WezTerm/Alacritty/Kitty",
            terminal.name
        )));
    }

    let mut args = terminal.base_args.clone();
    if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
        for tmpl in &terminal.title_args {
            args.push(tmpl.replace("{title}", title));
        }
    }
    if terminal.preset == TerminalPreset::Ghostty {
        for (key, value) in &terminal.env {
            args.push(format!("--env={key}={value}"));
        }
    }
    args.extend(terminal.exec_args.iter().cloned());
    args.extend(ssh_argv);

    Ok(LaunchSpec {
        program: terminal.program.clone(),
        args,
        working_dir: None,
        env: terminal.env.clone(),
    })
}

/// Constructs an injection-safe `ssh` argv vector from an [`SshConfig`].
pub fn build_ssh_argv(config: &SshConfig) -> Vec<String> {
    let mut argv = vec!["ssh".to_string()];
    if config.port != 22 {
        argv.push("-p".to_string());
        argv.push(config.port.to_string());
    }
    if let SshAuth::PrivateKey { key_path, .. } = &config.auth {
        argv.push("-i".to_string());
        argv.push(key_path.display().to_string());
    }
    if let Some(jump) = config
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|j| !j.is_empty())
    {
        argv.push("-J".to_string());
        argv.push(jump.to_string());
    }
    if config.keepalive_secs > 0 {
        argv.push("-o".to_string());
        argv.push(format!("ServerAliveInterval={}", config.keepalive_secs));
    }
    argv.push("--".to_string());
    argv.push(format!("{}@{}", config.username.trim(), config.host.trim()));
    argv
}

fn supports_direct_exec(terminal: &ExternalTerminalProfile) -> bool {
    !matches!(
        terminal.preset,
        TerminalPreset::ITerm2 | TerminalPreset::AppleTerminal
    ) || !terminal.exec_args.is_empty()
}

fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '=' | ':' | '@'))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_macos_local_and_ssh_launch_specs() {
        let presets = builtin_terminal_presets_for_os("macos");
        let ghostty = presets.iter().find(|t| t.id == "ghostty").unwrap();

        let local_bare = LocalTerminalConfig::default();
        let spec_bare = build_local_launch_spec(ghostty, &local_bare, None).unwrap();
        assert_eq!(spec_bare.program, "open");
        assert_eq!(spec_bare.args, vec!["-na", "Ghostty"]);

        let local_default = LocalTerminalConfig {
            working_dir: Some(PathBuf::from("/Users/dev/project")),
            ..LocalTerminalConfig::default()
        };
        let spec = build_local_launch_spec(ghostty, &local_default, Some("Dev Shell")).unwrap();
        assert_eq!(spec.program, "open");
        assert_eq!(
            spec.args,
            vec![
                "-na",
                "Ghostty",
                "--args",
                "--working-directory=/Users/dev/project",
                "--title=Dev Shell",
            ]
        );

        let local_custom_shell = LocalTerminalConfig {
            shell: Some("/opt/homebrew/bin/fish".into()),
            args: vec!["-l".into()],
            working_dir: Some(PathBuf::from("/tmp")),
            ..LocalTerminalConfig::default()
        };
        let spec_shell = build_local_launch_spec(ghostty, &local_custom_shell, None).unwrap();
        assert_eq!(
            spec_shell.args,
            vec![
                "-na",
                "Ghostty",
                "--args",
                "--working-directory=/tmp",
                "-e",
                "/opt/homebrew/bin/fish",
                "-l",
            ]
        );

        let ssh = SshConfig {
            host: "10.0.1.50".into(),
            port: 2222,
            username: "ops".into(),
            auth: SshAuth::PrivateKey {
                key_path: PathBuf::from("/Users/dev/.ssh/id_ed25519"),
                has_passphrase: false,
            },
            jump_host: Some("bastion.internal".into()),
            keepalive_secs: 30,
            terminal_target: Some(TerminalTarget::external("ghostty")),
        };
        let ssh_spec = build_ssh_launch_spec(ghostty, &ssh, Some("Prod")).unwrap();
        assert_eq!(ssh_spec.program, "open");
        assert_eq!(
            ssh_spec.args,
            vec![
                "-na",
                "Ghostty",
                "--args",
                "--title=Prod",
                "-e",
                "ssh",
                "-p",
                "2222",
                "-i",
                "/Users/dev/.ssh/id_ed25519",
                "-J",
                "bastion.internal",
                "-o",
                "ServerAliveInterval=30",
                "--",
                "ops@10.0.1.50",
            ]
        );
    }

    #[test]
    fn ghostty_linux_and_windows_terminal_presets_work() {
        let linux = builtin_terminal_presets_for_os("linux");
        let ghostty_linux = linux.iter().find(|t| t.id == "ghostty").unwrap();
        let mut local_env = BTreeMap::new();
        local_env.insert("RTERMX_ENV".into(), "dev".into());
        let spec = build_local_launch_spec(
            ghostty_linux,
            &LocalTerminalConfig {
                shell: Some("/bin/zsh".into()),
                working_dir: Some(PathBuf::from("/home/user")),
                env: local_env,
                ..LocalTerminalConfig::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(spec.program, "ghostty");
        assert_eq!(
            spec.args,
            vec![
                "--working-directory=/home/user",
                "--env=RTERMX_ENV=dev",
                "-e",
                "/bin/zsh"
            ]
        );

        let ssh = SshConfig {
            host: "10.0.0.5".into(),
            port: 2222,
            username: "ops".into(),
            ..SshConfig::default()
        };

        // Kitty and Foot must separate ssh flags (`-p`, `-o`) with `--` so terminal CLI doesn't parse them.
        for id in ["kitty", "foot"] {
            let term = linux.iter().find(|t| t.id == id).unwrap();
            let ssh_spec = build_ssh_launch_spec(term, &ssh, Some("Box")).unwrap();
            let sep_idx = ssh_spec.args.iter().position(|a| a == "--").unwrap();
            assert_eq!(
                ssh_spec.args.get(sep_idx + 1).map(String::as_str),
                Some("ssh")
            );
        }

        let windows = builtin_terminal_presets_for_os("windows");
        let wt = windows.iter().find(|t| t.id == "windows-terminal").unwrap();
        let wt_spec = build_local_launch_spec(
            wt,
            &LocalTerminalConfig {
                working_dir: Some(PathBuf::from("C:\\Workspace")),
                ..LocalTerminalConfig::default()
            },
            Some("Work"),
        )
        .unwrap();
        assert_eq!(wt_spec.program, "wt");
        assert_eq!(wt_spec.args, vec!["-d", "C:\\Workspace", "--title", "Work"]);

        // Windows Terminal SSH must also include `--` before `ssh -p 2222` so `wt` doesn't treat `-p` as profile.
        let wt_ssh = build_ssh_launch_spec(wt, &ssh, Some("Prod")).unwrap();
        assert_eq!(wt_ssh.args[..4], ["--title", "Prod", "--", "ssh"]);
    }

    #[test]
    fn custom_terminal_validation_rejects_bad_ids_and_programs() {
        let mut bad = ExternalTerminalProfile::custom("bad id/..", "Bad", "/usr/bin/term");
        assert!(bad.validate().is_err());

        bad.id = "my-ghostty".into();
        bad.program = "   ".into();
        assert!(bad.validate().is_err());

        bad.program = "/Applications/Ghostty.app/Contents/MacOS/ghostty".into();
        assert!(bad.validate().is_ok());

        assert!(TerminalTarget::external("../evil").validate().is_err());
        assert!(TerminalTarget::external("bad id").validate().is_err());
        assert!(TerminalTarget::external(" ghostty ").validate().is_err());
        assert!(
            TerminalTarget::external("ghostty-nightly")
                .validate()
                .is_ok()
        );
    }
}
