use std::path::PathBuf;

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, CoreError, LocalTerminalConfig, ProfileStore,
    ProtocolKind, S3Config, SftpConfig, SmbConfig, SshAuth, SshConfig,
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
            }),
            ProtocolKind::Ssh => {
                let port = parse_port_field(&self.port, 22)?;
                ConnectionConfig::Ssh(SshConfig {
                    host: self.host.trim().to_string(),
                    port,
                    username: self.username.trim().to_string(),
                    auth: build_ssh_auth(&self.key_path),
                    jump_host: None,
                    keepalive_secs: 30,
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
