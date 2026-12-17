use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, ExternalTerminalProfile, LaunchSpec, ProtocolError,
    build_local_launch_spec, build_ssh_launch_spec,
};

/// Result of probing whether an external/custom terminal is installed on the current machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedTerminal {
    pub profile: ExternalTerminalProfile,
    pub available: bool,
    pub resolved_path: Option<PathBuf>,
}

/// Abstract process launcher so external terminal launching (Ghostty, WezTerm, Alacritty, custom)
/// can be verified cleanly in unit tests without popping up real GUI windows.
pub trait TerminalLauncher: Send + Sync {
    fn launch(&self, spec: &LaunchSpec) -> Result<(), ProtocolError>;
}

/// Production OS launcher that spawns a detached external terminal process.
#[derive(Debug, Default)]
pub struct SystemTerminalLauncher;

impl TerminalLauncher for SystemTerminalLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<(), ProtocolError> {
        if let Some(dir) = &spec.working_dir
            && !dir.is_dir()
        {
            return Err(ProtocolError::NotFound(format!(
                "working directory does not exist: {}",
                dir.display()
            )));
        }

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = &spec.working_dir {
            cmd.current_dir(dir);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        cmd.spawn().map_err(|err| {
            ProtocolError::Io(format!(
                "failed to launch external terminal '{}': {err}",
                spec.display_command()
            ))
        })?;
        Ok(())
    }
}

/// Builds the launch specification for a Local Terminal or SSH profile and invokes `launcher`.
pub fn launch_profile_in_terminal(
    profile: &ConnectionProfile,
    terminal: &ExternalTerminalProfile,
    launcher: &dyn TerminalLauncher,
) -> Result<LaunchSpec, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    let spec = match &profile.config {
        ConnectionConfig::LocalTerminal(cfg) => {
            build_local_launch_spec(terminal, cfg, Some(&profile.name))
                .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?
        }
        ConnectionConfig::Ssh(cfg) => build_ssh_launch_spec(terminal, cfg, Some(&profile.name))
            .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?,
        other => {
            return Err(ProtocolError::InvalidConfig(format!(
                "{} profiles cannot be launched in an external terminal",
                other.kind()
            )));
        }
    };

    launcher.launch(&spec)?;
    Ok(spec)
}

/// Probes every provided [`ExternalTerminalProfile`] against macOS `.app` bundles and `$PATH`.
pub fn detect_installed_terminals(profiles: &[ExternalTerminalProfile]) -> Vec<DetectedTerminal> {
    profiles
        .iter()
        .cloned()
        .map(|profile| {
            let resolved_path = probe_terminal_location(&profile);
            let available = resolved_path.is_some();
            DetectedTerminal {
                profile,
                available,
                resolved_path,
            }
        })
        .collect()
}

fn probe_terminal_location(profile: &ExternalTerminalProfile) -> Option<PathBuf> {
    // 1. On macOS, if an app bundle is declared (e.g. Ghostty.app), check standard Applications dirs.
    if let Some(bundle) = &profile.app_bundle
        && let Some(found) = find_macos_app_bundle(bundle)
    {
        return Some(found);
    }

    // 2. If `program` is not the generic macOS `open` launcher, check direct path or `$PATH`.
    let program = profile.program.trim();
    if program.is_empty() || (cfg!(target_os = "macos") && program == "open") {
        return None;
    }

    let as_path = Path::new(program);
    if as_path.is_absolute() || program.contains('/') || program.contains('\\') {
        return as_path.exists().then(|| as_path.to_path_buf());
    }

    find_in_path(program)
}

fn find_macos_app_bundle(bundle_name: &str) -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/Applications").join(bundle_name),
        PathBuf::from("/System/Applications").join(bundle_name),
        PathBuf::from("/System/Applications/Utilities").join(bundle_name),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Applications").join(bundle_name));
    }
    candidates.into_iter().find(|path| path.exists())
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{binary}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}
