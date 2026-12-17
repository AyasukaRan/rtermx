use std::path::PathBuf;

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, CoreError, ExternalTerminalProfile, LocalTerminalConfig,
    ProfileStore, ProtocolKind, S3Config, SftpConfig, SmbConfig, SshAuth, SshConfig,
    TerminalPreset, TerminalTarget,
};

/// Editable form state for creating a new connection profile across all 5 protocols.
#[derive(Debug, Clone)]
pub struct ConnectionDraft {
    pub protocol: ProtocolKind,
    pub name: String,
    pub group: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub key_path: String,
    pub jump_host: String,
    pub remote_path: String,
    pub smb_share: String,
    pub smb_domain: String,
    pub s3_bucket: String,
    pub s3_region: String,
    pub s3_endpoint: String,
    pub s3_prefix: String,
    pub s3_path_style: bool,
    pub local_shell: String,
    pub local_working_dir: String,
    /// Optional per-profile terminal override (`None` = use global default terminal).
    pub terminal_target: Option<TerminalTarget>,
    pub notes: String,
    pub error: Option<String>,
}

impl Default for ConnectionDraft {
    fn default() -> Self {
        Self::for_protocol(ProtocolKind::Ssh)
    }
}

impl ConnectionDraft {
    pub fn for_protocol(protocol: ProtocolKind) -> Self {
        let port = protocol
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default();
        let default_user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "root".to_string());
        Self {
            protocol,
            name: String::new(),
            group: String::new(),
            host: String::new(),
            port,
            username: default_user,
            key_path: String::new(),
            jump_host: String::new(),
            remote_path: "/".to_string(),
            smb_share: String::new(),
            smb_domain: String::new(),
            s3_bucket: String::new(),
            s3_region: "us-east-1".to_string(),
            s3_endpoint: String::new(),
            s3_prefix: String::new(),
            s3_path_style: false,
            local_shell: String::new(),
            local_working_dir: String::new(),
            terminal_target: None,
            notes: String::new(),
            error: None,
        }
    }

    /// Switches protocol and updates the default port if it still matches the previous default.
    pub fn set_protocol(&mut self, next: ProtocolKind) {
        let prev_default = self
            .protocol
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default();
        if self.port.trim().is_empty() || self.port.trim() == prev_default {
            self.port = next
                .default_port()
                .map(|p| p.to_string())
                .unwrap_or_default();
        }
        self.protocol = next;
        self.error = None;
    }

    /// Validates form inputs and constructs a [`ConnectionProfile`].
    pub fn build_profile(&self, store: &ProfileStore) -> Result<ConnectionProfile, CoreError> {
        let config = match self.protocol {
            ProtocolKind::LocalTerminal => ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: non_empty(&self.local_shell),
                args: Vec::new(),
                working_dir: non_empty(&self.local_working_dir).map(PathBuf::from),
                env: Default::default(),
                terminal_target: self.terminal_target.clone(),
            }),
            ProtocolKind::Ssh => {
                let port = parse_port_field(&self.port, 22)?;
                ConnectionConfig::Ssh(SshConfig {
                    host: self.host.trim().to_string(),
                    port,
                    username: self.username.trim().to_string(),
                    auth: build_ssh_auth(&self.key_path),
                    jump_host: non_empty(&self.jump_host),
                    keepalive_secs: 30,
                    terminal_target: self.terminal_target.clone(),
                })
            }
            ProtocolKind::Sftp => {
                let port = parse_port_field(&self.port, 22)?;
                let remote_path = non_empty(&self.remote_path).unwrap_or_else(|| "/".to_string());
                ConnectionConfig::Sftp(SftpConfig {
                    host: self.host.trim().to_string(),
                    port,
                    username: self.username.trim().to_string(),
                    auth: build_ssh_auth(&self.key_path),
                    remote_path,
                })
            }
            ProtocolKind::Smb => {
                let port = parse_port_field(&self.port, 445)?;
                let remote_path = non_empty(&self.remote_path).unwrap_or_else(|| "/".to_string());
                ConnectionConfig::Smb(SmbConfig {
                    host: self.host.trim().to_string(),
                    port,
                    share: self.smb_share.trim().to_string(),
                    domain: non_empty(&self.smb_domain),
                    username: non_empty(&self.username),
                    remote_path,
                })
            }
            ProtocolKind::S3 => {
                let endpoint = non_empty(&self.s3_endpoint);
                let use_tls = endpoint
                    .as_deref()
                    .map(|ep| !ep.starts_with("http://"))
                    .unwrap_or(true);
                ConnectionConfig::S3(S3Config {
                    endpoint,
                    region: self.s3_region.trim().to_string(),
                    bucket: self.s3_bucket.trim().to_string(),
                    prefix: self.s3_prefix.trim().to_string(),
                    access_key_id: None,
                    force_path_style: self.s3_path_style,
                    use_tls,
                })
            }
        };

        config.validate()?;

        let display_name = non_empty(&self.name).unwrap_or_else(|| match &config {
            ConnectionConfig::LocalTerminal(_) => "Local Shell".to_string(),
            ConnectionConfig::Ssh(c) => format!("SSH {}@{}", c.username, c.host),
            ConnectionConfig::Sftp(c) => format!("SFTP {}@{}", c.username, c.host),
            ConnectionConfig::Smb(c) => format!("SMB {}/{}", c.host, c.share),
            ConnectionConfig::S3(c) => format!("S3 {}", c.bucket),
        });

        let id = store.next_unique_id(self.protocol, &display_name);
        let mut profile = ConnectionProfile::new(id, display_name, config);
        profile.group = non_empty(&self.group);
        profile.notes = self.notes.trim().to_string();
        profile.validate()?;
        Ok(profile)
    }
}

/// Editable form state for defining a custom external terminal emulator (e.g. custom Ghostty binary
/// or wrapper flags).
#[derive(Debug, Clone, Default)]
pub struct CustomTerminalDraft {
    pub id: String,
    pub name: String,
    pub program: String,
    pub base_args: String,
    pub working_dir_args: String,
    pub exec_args: String,
    pub error: Option<String>,
}

impl CustomTerminalDraft {
    pub fn ghostty_example() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            program: String::new(),
            base_args: String::new(),
            working_dir_args: "--working-directory={cwd}".to_string(),
            exec_args: "-e".to_string(),
            error: None,
        }
    }

    /// Builds a validated [`ExternalTerminalProfile`] from the form fields.
    pub fn build_terminal(&self) -> Result<ExternalTerminalProfile, CoreError> {
        let name = self.name.trim().to_string();
        let program = self.program.trim().to_string();
        let id = non_empty(&self.id).unwrap_or_else(|| slugify_terminal_id(&name));

        let profile = ExternalTerminalProfile {
            id,
            name,
            preset: TerminalPreset::Custom,
            program,
            base_args: split_whitespace_args(&self.base_args),
            working_dir_args: split_whitespace_args(&self.working_dir_args),
            title_args: Vec::new(),
            exec_args: split_whitespace_args(&self.exec_args),
            app_bundle: None,
            env: Default::default(),
            builtin: false,
        };
        profile.validate()?;
        Ok(profile)
    }
}

fn slugify_terminal_id(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        "custom-terminal".to_string()
    } else {
        trimmed.to_string()
    }
}

fn split_whitespace_args(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(ToString::to_string).collect()
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_ssh_auth(key_path: &str) -> SshAuth {
    match non_empty(key_path) {
        Some(path) => SshAuth::PrivateKey {
            key_path: PathBuf::from(path),
            has_passphrase: false,
        },
        None => SshAuth::Agent,
    }
}

fn parse_port_field(raw: &str, default_port: u16) -> Result<u16, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default_port);
    }
    let port: u16 = trimmed
        .parse()
        .map_err(|_| CoreError::Validation(format!("invalid port '{trimmed}'")))?;
    if port == 0 {
        return Err(CoreError::Validation(
            "port must be between 1 and 65535".into(),
        ));
    }
    Ok(port)
}
