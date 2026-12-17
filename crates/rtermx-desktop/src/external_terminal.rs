use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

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
        cmd.args(&spec.args);
        if let Some(dir) = &spec.working_dir {
            cmd.current_dir(dir);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        // macOS `open` is a fast, non-blocking launcher utility that exits immediately with a
        // non-zero status + stderr message if the target app bundle is missing or invalid.
        let is_macos_open =
            cfg!(target_os = "macos") && matches!(spec.program.as_str(), "open" | "/usr/bin/open");
        if is_macos_open {
            cmd.stdin(Stdio::null());
            let output = cmd.output().map_err(|err| {
                ProtocolError::Io(format!(
                    "failed to execute macOS open for '{}': {err}",
                    spec.display_command()
                ))
            })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let detail = if stderr.is_empty() {
                    format!("exited with {}", output.status)
                } else {
                    stderr
                };
                return Err(ProtocolError::Io(format!(
                    "failed to launch external terminal '{}': {detail}",
                    spec.display_command()
                )));
            }
            return Ok(());
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|err| {
            ProtocolError::Io(format!(
                "failed to launch external terminal '{}': {err}",
                spec.display_command()
            ))
        })?;
        // Reap the detached GUI terminal process in a lightweight background thread to prevent
        // zombie processes from accumulating while rtermx stays open.
        let _ = thread::Builder::new()
            .name("rtermx-term-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }
}

/// Builds the launch specification for a Local Terminal or SSH profile, resolves macOS `.app`
/// bundle executables when the CLI binary isn't on `$PATH`, and invokes `launcher`.
pub fn launch_profile_in_terminal(
    profile: &ConnectionProfile,
    terminal: &ExternalTerminalProfile,
    launcher: &dyn TerminalLauncher,
) -> Result<LaunchSpec, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    let effective_terminal = resolve_terminal_for_launch(terminal);
    let spec = match &profile.config {
        ConnectionConfig::LocalTerminal(cfg) => {
            build_local_launch_spec(&effective_terminal, cfg, Some(&profile.name))
                .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?
        }
        ConnectionConfig::Ssh(cfg) => {
            build_ssh_launch_spec(&effective_terminal, cfg, Some(&profile.name))
                .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?
        }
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

fn resolve_terminal_for_launch(terminal: &ExternalTerminalProfile) -> ExternalTerminalProfile {
    let mut resolved = terminal.clone();
    let program = terminal.program.trim();
    if program.is_empty()
        || (cfg!(target_os = "macos") && matches!(program, "open" | "/usr/bin/open"))
    {
        return resolved;
    }

    let as_path = Path::new(program);
    if as_path.is_absolute() || program.contains('/') || program.contains('\\') {
        return resolved;
    }
    if find_in_path(program).is_some() {
        return resolved;
    }
    if let Some(bundle) = &terminal.app_bundle
        && let Some(bundle_path) = find_macos_app_bundle(bundle)
        && let Some(bin_path) = resolve_macos_bundle_executable(&bundle_path, program)
    {
        resolved.program = bin_path.display().to_string();
    }
    resolved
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
    let program = profile.program.trim();
    let uses_macos_open = cfg!(target_os = "macos") && matches!(program, "open" | "/usr/bin/open");

    // 1. For macOS `open`-launched apps (Ghostty, iTerm2, Apple Terminal), check `.app` bundle.
    if uses_macos_open {
        return profile
            .app_bundle
            .as_deref()
            .and_then(find_macos_app_bundle);
    }

    if program.is_empty() {
        return None;
    }

    // 2. Direct path or `$PATH` lookup.
    let as_path = Path::new(program);
    if as_path.is_absolute() || program.contains('/') || program.contains('\\') {
        return as_path.exists().then(|| as_path.to_path_buf());
    }
    if let Some(in_path) = find_in_path(program) {
        return Some(in_path);
    }

    // 3. On macOS, check inside the declared `.app` bundle (`Contents/MacOS/<program>`) so
    //    terminals like WezTerm, Alacritty, and Kitty work even without `$PATH` symlinks.
    if let Some(bundle) = &profile.app_bundle
        && let Some(bundle_path) = find_macos_app_bundle(bundle)
    {
        return resolve_macos_bundle_executable(&bundle_path, program);
    }
    None
}

/// Resolves the executable binary inside a macOS `.app` bundle (`<bundle>/Contents/MacOS/<program>`).
pub(crate) fn resolve_macos_bundle_executable(
    bundle_path: &Path,
    program: &str,
) -> Option<PathBuf> {
    let macos_dir = bundle_path.join("Contents").join("MacOS");
    let direct = macos_dir.join(program);
    if direct.is_file() {
        return Some(direct);
    }
    let needle = program.to_ascii_lowercase();
    std::fs::read_dir(&macos_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase() == needle)
        })
}

fn find_macos_app_bundle(bundle_name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(bundle_name);
    if direct.is_absolute() && direct.exists() {
        return Some(direct);
    }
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
