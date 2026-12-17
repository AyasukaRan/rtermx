use std::path::{Component, Path, PathBuf};

use rtermx_core::ProtocolKind;
use serde::{Deserialize, Serialize};

use crate::PluginError;

/// Current host-plugin wire protocol API version.
pub const PLUGIN_API_VERSION: u32 = 1;

/// Capabilities a plugin can provide to `rtermx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginCapability {
    RemoteFs,
    ShellSession,
    EndpointProbe,
}

impl PluginCapability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RemoteFs => "Remote Filesystem",
            Self::ShellSession => "Shell Session",
            Self::EndpointProbe => "Endpoint Probe",
        }
    }
}

/// On-disk plugin metadata stored in `<plugins_dir>/<plugin_id>/plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Unique identifier (e.g. `"rtermx-plugin-sftp"`, `"rtermx-plugin-smb"`, `"rtermx-plugin-s3"`).
    pub id: String,
    pub name: String,
    pub version: String,
    /// Wire protocol API version supported by this plugin (must equal [`PLUGIN_API_VERSION`]).
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Connection protocols handled by this plugin.
    pub protocols: Vec<ProtocolKind>,
    /// Capabilities exposed by this plugin.
    pub capabilities: Vec<PluginCapability>,
    /// Relative path to the executable inside `<plugins_dir>/<plugin_id>/`.
    pub entrypoint: String,
    /// Lowercase hex SHA-256 digest of the entrypoint binary, verified before install and spawn.
    pub checksum_sha256: String,
}

const fn default_api_version() -> u32 {
    PLUGIN_API_VERSION
}

impl PluginManifest {
    /// Validates identifier safety, entrypoint path containment, capability declarations,
    /// and SHA-256 format.
    pub fn validate(&self) -> Result<(), PluginError> {
        validate_plugin_id(&self.id)?;
        if self.name.trim().is_empty() {
            return Err(PluginError::InvalidManifest(
                "plugin name cannot be empty".into(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(PluginError::InvalidManifest(
                "plugin version cannot be empty".into(),
            ));
        }
        if self.protocols.is_empty() {
            return Err(PluginError::InvalidManifest(
                "plugin must declare at least one protocol".into(),
            ));
        }
        if self.capabilities.is_empty() {
            return Err(PluginError::InvalidManifest(
                "plugin must declare at least one capability".into(),
            ));
        }
        validate_safe_relative_path(&self.entrypoint)?;
        validate_sha256_hex(&self.checksum_sha256)?;
        Ok(())
    }

    pub const fn is_api_compatible(&self) -> bool {
        self.api_version == PLUGIN_API_VERSION
    }

    pub fn supports_protocol(&self, protocol: ProtocolKind) -> bool {
        self.protocols.contains(&protocol)
    }

    pub fn supports_capability(&self, cap: PluginCapability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Safely resolves the entrypoint binary path inside `install_dir`.
    pub fn resolve_entrypoint(&self, install_dir: &Path) -> Result<PathBuf, PluginError> {
        let rel = validate_safe_relative_path(&self.entrypoint)?;
        Ok(install_dir.join(rel))
    }
}

/// Validates that a plugin ID is safe for use as a directory name (no traversal or separators).
pub fn validate_plugin_id(id: &str) -> Result<(), PluginError> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed != id {
        return Err(PluginError::InvalidManifest(
            "plugin id cannot be empty or contain surrounding whitespace".into(),
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(PluginError::UnsafePath(format!(
            "plugin id '{id}' contains disallowed path traversal sequence"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(PluginError::InvalidManifest(format!(
            "plugin id '{id}' may only contain ASCII letters, digits, '-', '_', '.'"
        )));
    }
    Ok(())
}

/// Validates that a manifest relative path stays strictly inside its plugin install directory.
pub fn validate_safe_relative_path(raw: &str) -> Result<PathBuf, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::InvalidManifest(
            "plugin entrypoint path cannot be empty".into(),
        ));
    }
    if trimmed.contains('\\') {
        return Err(PluginError::UnsafePath(format!(
            "entrypoint '{raw}' must use forward slashes only"
        )));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(PluginError::UnsafePath(format!(
            "entrypoint '{raw}' must be a relative path"
        )));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PluginError::UnsafePath(format!(
                    "entrypoint '{raw}' attempts to escape plugin directory"
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(PluginError::InvalidManifest(
            "plugin entrypoint path resolved to empty".into(),
        ));
    }
    Ok(normalized)
}

/// Validates that `digest` is a 64-character lowercase hexadecimal SHA-256 string.
pub fn validate_sha256_hex(digest: &str) -> Result<(), PluginError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(PluginError::InvalidManifest(format!(
            "checksum_sha256 must be 64 lowercase hex characters (got '{}')",
            digest
        )));
    }
    Ok(())
}
