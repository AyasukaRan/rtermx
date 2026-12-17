use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{CoreError, TerminalTarget};

/// Supported connection protocols in `rtermx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    LocalTerminal,
    Ssh,
    Sftp,
    Smb,
    S3,
}

impl ProtocolKind {
    /// All supported protocols in display order.
    pub const ALL: &'static [ProtocolKind] = &[
        ProtocolKind::LocalTerminal,
        ProtocolKind::Ssh,
        ProtocolKind::Sftp,
        ProtocolKind::Smb,
        ProtocolKind::S3,
    ];

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::LocalTerminal => "Local Terminal",
            Self::Ssh => "SSH",
            Self::Sftp => "SFTP",
            Self::Smb => "SMB",
            Self::S3 => "S3",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::LocalTerminal => "LOCAL",
            Self::Ssh => "SSH",
            Self::Sftp => "SFTP",
            Self::Smb => "SMB",
            Self::S3 => "S3",
        }
    }

    pub const fn scheme(self) -> &'static str {
        match self {
            Self::LocalTerminal => "local",
            Self::Ssh => "ssh",
            Self::Sftp => "sftp",
            Self::Smb => "smb",
            Self::S3 => "s3",
        }
    }

    pub const fn default_port(self) -> Option<u16> {
        match self {
            Self::LocalTerminal => None,
            Self::Ssh | Self::Sftp => Some(22),
            Self::Smb => Some(445),
            Self::S3 => Some(443),
        }
    }

    pub const fn supports_shell(self) -> bool {
        matches!(self, Self::LocalTerminal | Self::Ssh)
    }

    pub const fn supports_filesystem(self) -> bool {
        matches!(self, Self::Sftp | Self::Smb | Self::S3)
    }

    /// Returns true if this protocol is delivered as an on-demand plugin rather than compiled
    /// into the lightweight core binary.
    pub const fn is_plugin_protocol(self) -> bool {
        matches!(self, Self::Sftp | Self::Smb | Self::S3)
    }

    /// Returns the official plugin package identifier for plugin-managed protocols.
    pub const fn official_plugin_id(self) -> Option<&'static str> {
        match self {
            Self::Sftp => Some("rtermx-plugin-sftp"),
            Self::Smb => Some("rtermx-plugin-smb"),
            Self::S3 => Some("rtermx-plugin-s3"),
            Self::LocalTerminal | Self::Ssh => None,
        }
    }

    pub fn from_scheme(scheme: &str) -> Option<Self> {
        match scheme.trim().to_ascii_lowercase().as_str() {
            "local" | "local_terminal" | "term" => Some(Self::LocalTerminal),
            "ssh" => Some(Self::Ssh),
            "sftp" => Some(Self::Sftp),
            "smb" | "cifs" => Some(Self::Smb),
            "s3" => Some(Self::S3),
            _ => None,
        }
    }
}

impl fmt::Display for ProtocolKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Configuration for a local shell / PTY terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LocalTerminalConfig {
    /// Custom shell executable path (defaults to `$SHELL` on Unix or `cmd.exe` on Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Extra arguments passed to the shell binary.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Initial working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
    /// Extra environment variables injected into the PTY child process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Optional per-profile terminal target override (Embedded GPUI tab vs external terminal like Ghostty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_target: Option<TerminalTarget>,
}

/// Authentication strategy for SSH and SFTP sessions.
///
/// Raw secrets (passwords or key passphrases) are intentionally not stored in config files;
/// instead, profiles reference the SSH agent, a key file path, or a keyring entry name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum SshAuth {
    #[default]
    Agent,
    PrivateKey {
        key_path: PathBuf,
        #[serde(default)]
        has_passphrase: bool,
    },
    PasswordRef {
        keyring_account: String,
    },
}

/// Configuration for an SSH shell connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub auth: SshAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    #[serde(default = "default_keepalive")]
    pub keepalive_secs: u16,
    /// Optional per-profile terminal target override (Embedded vs external terminal like Ghostty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_target: Option<TerminalTarget>,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_ssh_port(),
            username: default_username(),
            auth: SshAuth::Agent,
            jump_host: None,
            keepalive_secs: default_keepalive(),
            terminal_target: None,
        }
    }
}

/// Configuration for an SFTP remote filesystem connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub auth: SshAuth,
    #[serde(default = "default_remote_root")]
    pub remote_path: String,
}

impl Default for SftpConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_ssh_port(),
            username: default_username(),
            auth: SshAuth::Agent,
            remote_path: default_remote_root(),
        }
    }
}

/// Configuration for an SMB/CIFS file share connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmbConfig {
    pub host: String,
    #[serde(default = "default_smb_port")]
    pub port: u16,
    pub share: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default = "default_remote_root")]
    pub remote_path: String,
}

impl Default for SmbConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_smb_port(),
            share: String::new(),
            domain: None,
            username: None,
            remote_path: default_remote_root(),
        }
    }
}

/// Configuration for an S3 / S3-compatible object storage connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Config {
    /// Optional custom endpoint URL (for MinIO, Cloudflare R2, Aliyun OSS, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default = "default_s3_region")]
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    /// Non-secret access key identifier or profile reference (secret key lives in keyring/env).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub force_path_style: bool,
    #[serde(default = "default_true")]
    pub use_tls: bool,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            endpoint: None,
            region: default_s3_region(),
            bucket: String::new(),
            prefix: String::new(),
            access_key_id: None,
            force_path_style: false,
            use_tls: true,
        }
    }
}

/// Protocol-specific connection configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case")]
pub enum ConnectionConfig {
    LocalTerminal(LocalTerminalConfig),
    Ssh(SshConfig),
    Sftp(SftpConfig),
    Smb(SmbConfig),
    S3(S3Config),
}

impl ConnectionConfig {
    pub const fn kind(&self) -> ProtocolKind {
        match self {
            Self::LocalTerminal(_) => ProtocolKind::LocalTerminal,
            Self::Ssh(_) => ProtocolKind::Ssh,
            Self::Sftp(_) => ProtocolKind::Sftp,
            Self::Smb(_) => ProtocolKind::Smb,
            Self::S3(_) => ProtocolKind::S3,
        }
    }

    /// Validates required fields and value ranges.
    pub fn validate(&self) -> Result<(), CoreError> {
        match self {
            Self::LocalTerminal(cfg) => {
                if let Some(shell) = &cfg.shell
                    && shell.trim().is_empty()
                {
                    return Err(CoreError::Validation(
                        "local terminal shell override cannot be blank".into(),
                    ));
                }
                if let Some(target) = &cfg.terminal_target {
                    target.validate()?;
                }
                Ok(())
            }
            Self::Ssh(cfg) => {
                validate_host(&cfg.host, "SSH")?;
                validate_port(cfg.port, "SSH")?;
                validate_ssh_username(&cfg.username, "SSH")?;
                validate_ssh_auth(&cfg.auth)?;
                if let Some(jump) = &cfg.jump_host {
                    let trimmed = jump.trim();
                    if trimmed.is_empty() {
                        return Err(CoreError::Validation(
                            "SSH jump host cannot be blank when specified".into(),
                        ));
                    }
                    if trimmed.starts_with('-')
                        || trimmed.contains(char::is_whitespace)
                        || trimmed.chars().any(char::is_control)
                    {
                        return Err(CoreError::Validation(format!(
                            "SSH jump host '{trimmed}' contains invalid characters or leading '-'"
                        )));
                    }
                }
                if let Some(target) = &cfg.terminal_target {
                    target.validate()?;
                }
                Ok(())
            }
            Self::Sftp(cfg) => {
                validate_host(&cfg.host, "SFTP")?;
                validate_port(cfg.port, "SFTP")?;
                validate_ssh_username(&cfg.username, "SFTP")?;
                validate_ssh_auth(&cfg.auth)?;
                if cfg.remote_path.trim().is_empty() {
                    return Err(CoreError::Validation(
                        "SFTP remote path cannot be empty".into(),
                    ));
                }
                Ok(())
            }
            Self::Smb(cfg) => {
                validate_host(&cfg.host, "SMB")?;
                validate_port(cfg.port, "SMB")?;
                validate_non_empty(&cfg.share, "SMB share name")?;
                if cfg.share.contains('/')
                    || cfg.share.contains('\\')
                    || cfg.share.chars().any(char::is_control)
                {
                    return Err(CoreError::Validation(
                        "SMB share name must not contain path separators or control characters"
                            .into(),
                    ));
                }
                Ok(())
            }
            Self::S3(cfg) => {
                validate_non_empty(&cfg.bucket, "S3 bucket")?;
                validate_non_empty(&cfg.region, "S3 region")?;
                if cfg.bucket.contains('/')
                    || cfg.bucket.contains(char::is_whitespace)
                    || cfg.bucket.chars().any(char::is_control)
                {
                    return Err(CoreError::Validation(
                        "S3 bucket name must not contain spaces, control chars, or '/'".into(),
                    ));
                }
                if let Some(endpoint) = &cfg.endpoint {
                    let trimmed = endpoint.trim();
                    if trimmed.is_empty() {
                        return Err(CoreError::Validation(
                            "S3 endpoint cannot be blank when specified".into(),
                        ));
                    }
                    if trimmed.contains(char::is_whitespace)
                        || trimmed.chars().any(char::is_control)
                    {
                        return Err(CoreError::Validation(
                            "S3 endpoint must not contain whitespace or control characters".into(),
                        ));
                    }
                    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
                        return Err(CoreError::Validation(
                            "S3 endpoint must start with 'https://' or 'http://'".into(),
                        ));
                    }
                    let Some((host, _port)) = parse_http_host_port(trimmed) else {
                        return Err(CoreError::Validation(format!(
                            "S3 endpoint '{trimmed}' has an invalid host or port"
                        )));
                    };
                    validate_host(&host, "S3 endpoint")?;
                }
                Ok(())
            }
        }
    }

    /// Returns a human-readable, secret-free endpoint summary for UI lists and logs.
    pub fn endpoint_summary(&self) -> String {
        match self {
            Self::LocalTerminal(cfg) => {
                let shell = cfg.shell.as_deref().unwrap_or("default shell");
                match &cfg.working_dir {
                    Some(dir) => format!("{shell} ({})", dir.display()),
                    None => shell.to_string(),
                }
            }
            Self::Ssh(cfg) => format!(
                "ssh://{}@{}:{}",
                cfg.username,
                format_host_for_uri(&cfg.host),
                cfg.port
            ),
            Self::Sftp(cfg) => format!(
                "sftp://{}@{}:{}{}",
                cfg.username,
                format_host_for_uri(&cfg.host),
                cfg.port,
                normalize_leading_slash(&cfg.remote_path)
            ),
            Self::Smb(cfg) => {
                let user_prefix = cfg
                    .username
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .map(|u| format!("{u}@"))
                    .unwrap_or_default();
                let suffix = if cfg.remote_path == "/" || cfg.remote_path.is_empty() {
                    String::new()
                } else {
                    normalize_leading_slash(&cfg.remote_path)
                };
                format!(
                    "smb://{user_prefix}{}:{}/{}{}",
                    format_host_for_uri(&cfg.host),
                    cfg.port,
                    cfg.share,
                    suffix
                )
            }
            Self::S3(cfg) => {
                let prefix = cfg.prefix.trim_start_matches('/');
                let location = if prefix.is_empty() {
                    format!("s3://{}", cfg.bucket)
                } else {
                    format!("s3://{}/{prefix}", cfg.bucket)
                };
                match &cfg.endpoint {
                    Some(ep) => format!("{location} @ {ep}"),
                    None => format!("{location} ({})", cfg.region),
                }
            }
        }
    }

    /// Returns the `(host, port)` TCP endpoint for network protocols, if applicable.
    pub fn tcp_target(&self) -> Option<(String, u16)> {
        match self {
            Self::LocalTerminal(_) => None,
            Self::Ssh(cfg) => Some((cfg.host.clone(), cfg.port)),
            Self::Sftp(cfg) => Some((cfg.host.clone(), cfg.port)),
            Self::Smb(cfg) => Some((cfg.host.clone(), cfg.port)),
            Self::S3(cfg) => {
                if let Some(endpoint) = &cfg.endpoint {
                    parse_http_host_port(endpoint)
                } else {
                    let port = if cfg.use_tls { 443 } else { 80 };
                    Some((format!("s3.{}.amazonaws.com", cfg.region), port))
                }
            }
        }
    }
}

/// Saved connection profile managed by `rtermx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    pub config: ConnectionConfig,
}

impl ConnectionProfile {
    pub fn new(id: impl Into<String>, name: impl Into<String>, config: ConnectionConfig) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            group: None,
            tags: Vec::new(),
            notes: String::new(),
            config,
        }
    }

    pub const fn kind(&self) -> ProtocolKind {
        self.config.kind()
    }

    pub fn endpoint_summary(&self) -> String {
        self.config.endpoint_summary()
    }

    /// Returns this profile's explicit terminal target override, if any.
    pub fn terminal_target(&self) -> Option<&TerminalTarget> {
        match &self.config {
            ConnectionConfig::LocalTerminal(cfg) => cfg.terminal_target.as_ref(),
            ConnectionConfig::Ssh(cfg) => cfg.terminal_target.as_ref(),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        validate_non_empty(&self.id, "profile id")?;
        validate_non_empty(&self.name, "profile name")?;
        self.config.validate()
    }
}

/// Parses a quick-connect URI into a validated [`ConnectionProfile`].
///
/// Supported schemes:
/// - `local://[/working/dir]`
/// - `ssh://[user@]host[:port]`
/// - `sftp://[user@]host[:port][/remote/path]`
/// - `smb://[user@]host[:port]/share[/remote/path]`
/// - `s3://bucket[/prefix][?region=...&endpoint=...]`
pub fn parse_quick_uri(raw: &str) -> Result<ConnectionProfile, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidUri("URI cannot be empty".into()));
    }
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| CoreError::InvalidUri("expected '<scheme>://...' format".into()))?;
    let kind = ProtocolKind::from_scheme(scheme)
        .ok_or_else(|| CoreError::InvalidUri(format!("unsupported protocol scheme '{scheme}'")))?;

    let (config, name) = match kind {
        ProtocolKind::LocalTerminal => {
            let (path_part, query_part) = split_query(rest);
            let working_dir = if path_part.is_empty() {
                None
            } else {
                Some(PathBuf::from(path_part))
            };
            let terminal_target = parse_terminal_query(query_part);
            let name = match &working_dir {
                Some(dir) => format!("Local ({})", dir.display()),
                None => "Local Terminal".to_string(),
            };
            (
                ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                    working_dir,
                    terminal_target,
                    ..LocalTerminalConfig::default()
                }),
                name,
            )
        }
        ProtocolKind::Ssh => {
            let (base_part, query_part) = split_query(rest);
            let (authority, path) = split_authority_and_path(base_part);
            if !path.is_empty() && path != "/" {
                return Err(CoreError::InvalidUri(
                    "SSH URI must not include a file path; use sftp:// for remote paths".into(),
                ));
            }
            let (user, host, port) = parse_authority(authority, 22)?;
            let username = user.unwrap_or_else(default_username);
            let terminal_target = parse_terminal_query(query_part);
            let name = format!("SSH {username}@{host}");
            (
                ConnectionConfig::Ssh(SshConfig {
                    host,
                    port,
                    username,
                    terminal_target,
                    ..SshConfig::default()
                }),
                name,
            )
        }
        ProtocolKind::Sftp => {
            let (base_part, _) = split_query(rest);
            let (authority, path) = split_authority_and_path(base_part);
            let (user, host, port) = parse_authority(authority, 22)?;
            let username = user.unwrap_or_else(default_username);
            let remote_path = if path.is_empty() {
                "/".to_string()
            } else {
                normalize_leading_slash(path)
            };
            let name = format!("SFTP {username}@{host}");
            (
                ConnectionConfig::Sftp(SftpConfig {
                    host,
                    port,
                    username,
                    remote_path,
                    ..SftpConfig::default()
                }),
                name,
            )
        }
        ProtocolKind::Smb => {
            let (base_part, _) = split_query(rest);
            let (authority, path) = split_authority_and_path(base_part);
            let (user, host, port) = parse_authority(authority, 445)?;
            let trimmed_path = path.trim_start_matches('/');
            let (share, sub_path) = match trimmed_path.split_once('/') {
                Some((s, sub)) => (s, format!("/{sub}")),
                None => (trimmed_path, "/".to_string()),
            };
            if share.is_empty() {
                return Err(CoreError::InvalidUri(
                    "SMB URI must include a share name (smb://host/share)".into(),
                ));
            }
            let name = format!("SMB {host}/{share}");
            (
                ConnectionConfig::Smb(SmbConfig {
                    host,
                    port,
                    share: share.to_string(),
                    username: user,
                    remote_path: sub_path,
                    ..SmbConfig::default()
                }),
                name,
            )
        }
        ProtocolKind::S3 => {
            let (path_part, query_part) = match rest.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (rest, None),
            };
            let (bucket, prefix) = match path_part.split_once('/') {
                Some((b, p)) => (b, p.to_string()),
                None => (path_part, String::new()),
            };
            if bucket.is_empty() {
                return Err(CoreError::InvalidUri(
                    "S3 URI must include a bucket name (s3://bucket/prefix)".into(),
                ));
            }
            let mut region = default_s3_region();
            let mut endpoint = None;
            let mut force_path_style = false;
            if let Some(query) = query_part {
                for pair in query.split('&').filter(|s| !s.is_empty()) {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "region" if !v.is_empty() => region = v.to_string(),
                            "endpoint" if !v.is_empty() => endpoint = Some(v.to_string()),
                            "path_style" => {
                                force_path_style = matches!(v, "1" | "true" | "yes");
                            }
                            _ => {}
                        }
                    }
                }
            }
            let use_tls = endpoint
                .as_deref()
                .map(|ep| !ep.starts_with("http://"))
                .unwrap_or(true);
            let name = format!("S3 {bucket}");
            (
                ConnectionConfig::S3(S3Config {
                    endpoint,
                    region,
                    bucket: bucket.to_string(),
                    prefix,
                    access_key_id: None,
                    force_path_style,
                    use_tls,
                }),
                name,
            )
        }
    };

    let id = slugify_id(kind.scheme(), &name);
    let profile = ConnectionProfile::new(id, name, config);
    profile.validate()?;
    Ok(profile)
}

fn validate_non_empty(value: &str, field: &str) -> Result<(), CoreError> {
    if value.trim().is_empty() {
        return Err(CoreError::Validation(format!("{field} cannot be empty")));
    }
    Ok(())
}

fn validate_host(host: &str, proto: &str) -> Result<(), CoreError> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(format!(
            "{proto} host cannot be empty"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(CoreError::Validation(format!(
            "{proto} host '{trimmed}' cannot start with '-'"
        )));
    }
    if trimmed.contains(char::is_whitespace)
        || trimmed.contains('/')
        || trimmed.chars().any(char::is_control)
    {
        return Err(CoreError::Validation(format!(
            "{proto} host '{trimmed}' contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_ssh_username(username: &str, proto: &str) -> Result<(), CoreError> {
    let trimmed = username.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(format!(
            "{proto} username cannot be empty"
        )));
    }
    if trimmed.starts_with('-')
        || trimmed.contains(char::is_whitespace)
        || trimmed.chars().any(char::is_control)
    {
        return Err(CoreError::Validation(format!(
            "{proto} username '{trimmed}' contains invalid characters or leading '-'"
        )));
    }
    Ok(())
}

fn validate_port(port: u16, proto: &str) -> Result<(), CoreError> {
    if port == 0 {
        return Err(CoreError::Validation(format!(
            "{proto} port must be between 1 and 65535"
        )));
    }
    Ok(())
}

fn validate_ssh_auth(auth: &SshAuth) -> Result<(), CoreError> {
    match auth {
        SshAuth::Agent => Ok(()),
        SshAuth::PrivateKey { key_path, .. } => {
            if key_path.as_os_str().is_empty() {
                return Err(CoreError::Validation(
                    "SSH private key path cannot be empty".into(),
                ));
            }
            Ok(())
        }
        SshAuth::PasswordRef { keyring_account } => {
            validate_non_empty(keyring_account, "keyring account")
        }
    }
}

fn split_query(rest: &str) -> (&str, Option<&str>) {
    match rest.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (rest, None),
    }
}

fn parse_terminal_query(query: Option<&str>) -> Option<TerminalTarget> {
    let query = query?;
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=')
            && k == "terminal"
            && !v.trim().is_empty()
        {
            let trimmed = v.trim();
            if trimmed.eq_ignore_ascii_case("embedded") {
                return Some(TerminalTarget::Embedded);
            }
            return Some(TerminalTarget::external(trimmed));
        }
    }
    None
}

fn split_authority_and_path(rest: &str) -> (&str, &str) {
    match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    }
}

fn parse_authority(
    authority: &str,
    default_port: u16,
) -> Result<(Option<String>, String, u16), CoreError> {
    if authority.is_empty() {
        return Err(CoreError::InvalidUri("missing host in URI".into()));
    }
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => {
            if u.trim().is_empty() {
                return Err(CoreError::InvalidUri(
                    "username before '@' cannot be empty".into(),
                ));
            }
            (Some(u.to_string()), hp)
        }
        None => (None, authority),
    };

    let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: [::1] or [::1]:2222
        let (addr, tail) = rest
            .split_once(']')
            .ok_or_else(|| CoreError::InvalidUri("unclosed IPv6 bracket in host".into()))?;
        if addr.is_empty() {
            return Err(CoreError::InvalidUri("empty IPv6 address".into()));
        }
        let port = if tail.is_empty() {
            default_port
        } else if let Some(port_str) = tail.strip_prefix(':') {
            parse_port(port_str)?
        } else {
            return Err(CoreError::InvalidUri(format!(
                "unexpected characters after IPv6 address: '{tail}'"
            )));
        };
        (addr.to_string(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            return Err(CoreError::InvalidUri(
                "IPv6 addresses must be enclosed in brackets, e.g. [::1]:22".into(),
            ));
        }
        if h.is_empty() {
            return Err(CoreError::InvalidUri("missing host before ':'".into()));
        }
        (h.to_string(), parse_port(p)?)
    } else {
        (host_port.to_string(), default_port)
    };

    if host.is_empty() {
        return Err(CoreError::InvalidUri("missing host in URI".into()));
    }
    Ok((user, host, port))
}

fn parse_port(raw: &str) -> Result<u16, CoreError> {
    let port: u16 = raw
        .parse()
        .map_err(|_| CoreError::InvalidUri(format!("invalid port '{raw}'")))?;
    if port == 0 {
        return Err(CoreError::InvalidUri("port cannot be 0".into()));
    }
    Ok(port)
}

fn parse_http_host_port(endpoint: &str) -> Option<(String, u16)> {
    let (default_port, rest) = if let Some(r) = endpoint.strip_prefix("https://") {
        (443, r)
    } else {
        (80, endpoint.strip_prefix("http://")?)
    };
    let authority = rest.split('/').next()?;
    let (_, host, port) = parse_authority(authority, default_port).ok()?;
    Some((host, port))
}

fn format_host_for_uri(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn normalize_leading_slash(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn slugify_id(prefix: &str, name: &str) -> String {
    let mut slug = String::from(prefix);
    slug.push('-');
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
    slug.trim_end_matches('-').to_string()
}

const fn default_ssh_port() -> u16 {
    22
}

const fn default_smb_port() -> u16 {
    445
}

const fn default_keepalive() -> u16 {
    30
}

const fn default_true() -> bool {
    true
}

fn default_remote_root() -> String {
    "/".to_string()
}

fn default_s3_region() -> String {
    "us-east-1".to_string()
}

fn default_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_uri_parses_all_five_protocols() {
        let local = parse_quick_uri("local:///tmp").unwrap();
        assert_eq!(local.kind(), ProtocolKind::LocalTerminal);
        assert_eq!(local.endpoint_summary(), "default shell (/tmp)");

        let ssh = parse_quick_uri("ssh://alice@10.0.0.5:2222").unwrap();
        assert_eq!(ssh.kind(), ProtocolKind::Ssh);
        assert_eq!(ssh.endpoint_summary(), "ssh://alice@10.0.0.5:2222");
        assert_eq!(
            ssh.config.tcp_target(),
            Some(("10.0.0.5".to_string(), 2222))
        );

        let sftp = parse_quick_uri("sftp://deploy@files.example.com/var/www").unwrap();
        assert_eq!(sftp.kind(), ProtocolKind::Sftp);
        assert_eq!(
            sftp.endpoint_summary(),
            "sftp://deploy@files.example.com:22/var/www"
        );

        let smb = parse_quick_uri("smb://bob@nas.local:445/media/videos").unwrap();
        assert_eq!(smb.kind(), ProtocolKind::Smb);
        assert_eq!(
            smb.endpoint_summary(),
            "smb://bob@nas.local:445/media/videos"
        );

        let s3 = parse_quick_uri(
            "s3://backups/2026?region=ap-east-1&endpoint=https://minio.local:9000&path_style=true",
        )
        .unwrap();
        assert_eq!(s3.kind(), ProtocolKind::S3);
        assert_eq!(
            s3.config.tcp_target(),
            Some(("minio.local".to_string(), 9000))
        );
        assert!(s3.endpoint_summary().contains("s3://backups/2026"));
    }

    #[test]
    fn quick_uri_handles_ipv6_hosts() {
        let ssh = parse_quick_uri("ssh://root@[::1]:2200").unwrap();
        assert_eq!(ssh.endpoint_summary(), "ssh://root@[::1]:2200");
        assert_eq!(ssh.config.tcp_target(), Some(("::1".to_string(), 2200)));
    }

    #[test]
    fn quick_uri_rejects_malformed_inputs() {
        assert!(parse_quick_uri("").is_err());
        assert!(parse_quick_uri("   ").is_err());
        assert!(parse_quick_uri("not-a-uri").is_err());
        assert!(parse_quick_uri("ftp://example.com").is_err());
        assert!(parse_quick_uri("ssh://").is_err());
        assert!(parse_quick_uri("ssh://@host").is_err());
        assert!(parse_quick_uri("ssh://host:0").is_err());
        assert!(parse_quick_uri("ssh://host:99999").is_err());
        assert!(parse_quick_uri("ssh://host/some/path").is_err());
        assert!(parse_quick_uri("smb://host").is_err());
        assert!(parse_quick_uri("s3://").is_err());
        assert!(parse_quick_uri("ssh://[::1").is_err());
        assert!(parse_quick_uri("ssh://::1").is_err());
        assert!(parse_quick_uri("ssh://fe80::1").is_err());
        assert!(parse_quick_uri("s3://bucket?endpoint=ftp://invalid").is_err());
        assert!(parse_quick_uri("s3://bucket?endpoint=https://minio:99999").is_err());
        assert!(parse_quick_uri("s3://bucket?endpoint=https://:9000").is_err());
        assert!(parse_quick_uri("ssh://-oProxyCommand=id@example.com").is_err());
        assert!(parse_quick_uri("ssh://alice@-oProxyCommand=id").is_err());
        assert!(parse_quick_uri("local:///tmp?terminal=../evil").is_err());
    }

    #[test]
    fn validation_catches_bad_configs() {
        let bad_ssh = ConnectionConfig::Ssh(SshConfig {
            host: "bad host".into(),
            port: 22,
            username: "root".into(),
            ..SshConfig::default()
        });
        assert!(bad_ssh.validate().is_err());

        let ssh_flag_injection = ConnectionConfig::Ssh(SshConfig {
            host: "10.0.0.1".into(),
            port: 22,
            username: "-oProxyCommand=evil".into(),
            ..SshConfig::default()
        });
        assert!(ssh_flag_injection.validate().is_err());

        let ssh_bad_jump = ConnectionConfig::Ssh(SshConfig {
            host: "10.0.0.1".into(),
            port: 22,
            username: "ops".into(),
            jump_host: Some("-oProxyCommand=evil".into()),
            ..SshConfig::default()
        });
        assert!(ssh_bad_jump.validate().is_err());

        let bad_smb = ConnectionConfig::Smb(SmbConfig {
            host: "nas".into(),
            port: 445,
            share: "a/b".into(),
            ..SmbConfig::default()
        });
        assert!(bad_smb.validate().is_err());

        let bad_s3 = ConnectionConfig::S3(S3Config {
            endpoint: Some("ftp://minio:9000".into()),
            region: "us-east-1".into(),
            bucket: "my-bucket".into(),
            ..S3Config::default()
        });
        assert!(bad_s3.validate().is_err());

        let bad_s3_port = ConnectionConfig::S3(S3Config {
            endpoint: Some("https://minio.local:99999".into()),
            region: "us-east-1".into(),
            bucket: "my-bucket".into(),
            ..S3Config::default()
        });
        assert!(bad_s3_port.validate().is_err());

        let bad_s3_no_host = ConnectionConfig::S3(S3Config {
            endpoint: Some("https://:9000".into()),
            region: "us-east-1".into(),
            bucket: "my-bucket".into(),
            ..S3Config::default()
        });
        assert!(bad_s3_no_host.validate().is_err());

        let bad_key = ConnectionConfig::Sftp(SftpConfig {
            host: "host".into(),
            port: 22,
            username: "user".into(),
            auth: SshAuth::PrivateKey {
                key_path: PathBuf::new(),
                has_passphrase: false,
            },
            remote_path: "/".into(),
        });
        assert!(bad_key.validate().is_err());
    }

    #[test]
    fn quick_uri_supports_terminal_query_and_plugin_protocol_metadata() {
        let local_ghostty = parse_quick_uri("local:///tmp?terminal=ghostty").unwrap();
        assert_eq!(
            local_ghostty.terminal_target(),
            Some(&TerminalTarget::external("ghostty"))
        );

        let ssh_ghostty = parse_quick_uri("ssh://ops@10.0.0.2:2222?terminal=ghostty").unwrap();
        assert_eq!(
            ssh_ghostty.terminal_target(),
            Some(&TerminalTarget::external("ghostty"))
        );

        let ssh_embedded = parse_quick_uri("ssh://ops@10.0.0.2?terminal=embedded").unwrap();
        assert_eq!(
            ssh_embedded.terminal_target(),
            Some(&TerminalTarget::Embedded)
        );

        assert!(!ProtocolKind::LocalTerminal.is_plugin_protocol());
        assert!(!ProtocolKind::Ssh.is_plugin_protocol());
        assert!(ProtocolKind::Sftp.is_plugin_protocol());
        assert!(ProtocolKind::Smb.is_plugin_protocol());
        assert!(ProtocolKind::S3.is_plugin_protocol());
        assert_eq!(
            ProtocolKind::Sftp.official_plugin_id(),
            Some("rtermx-plugin-sftp")
        );
        assert_eq!(
            ProtocolKind::Smb.official_plugin_id(),
            Some("rtermx-plugin-smb")
        );
        assert_eq!(
            ProtocolKind::S3.official_plugin_id(),
            Some("rtermx-plugin-s3")
        );
    }
}
