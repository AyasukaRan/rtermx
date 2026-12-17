use std::collections::BTreeMap;

use rtermx_core::ProtocolKind;
use serde::{Deserialize, Serialize};

use crate::{
    PLUGIN_API_VERSION, PluginCapability, PluginError, PluginManifest, validate_plugin_id,
    validate_safe_relative_path, validate_sha256_hex,
};

/// Downloadable binary artifact for a specific target platform triple.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginArtifact {
    /// Download URL (`https://...` or `file://...` for local offline testing).
    pub url: String,
    /// Expected lowercase hex SHA-256 digest of the downloaded binary.
    pub sha256: String,
    /// Relative executable filename inside the plugin install directory.
    pub entrypoint: String,
    /// Approximate binary size in kilobytes.
    pub size_kb: u64,
}

/// Registry catalog metadata for an installable on-demand protocol plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    pub description: String,
    pub author: String,
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    pub protocols: Vec<ProtocolKind>,
    pub capabilities: Vec<PluginCapability>,
    pub planned_crate: String,
    pub estimated_size_kb: u64,
    /// Optional platform target triple -> downloadable binary artifact.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artifacts: BTreeMap<String, PluginArtifact>,
}

const fn default_api_version() -> u32 {
    PLUGIN_API_VERSION
}

impl PluginCatalogEntry {
    /// Converts this catalog entry and a selected platform artifact into an installable
    /// [`PluginManifest`].
    pub fn to_manifest(&self, artifact: &PluginArtifact) -> PluginManifest {
        PluginManifest {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            api_version: self.api_version,
            description: self.description.clone(),
            author: self.author.clone(),
            license: self.license.clone(),
            homepage: self.homepage.clone(),
            protocols: self.protocols.clone(),
            capabilities: self.capabilities.clone(),
            entrypoint: artifact.entrypoint.clone(),
            checksum_sha256: artifact.sha256.clone(),
        }
    }
}

/// Collection of discoverable on-demand plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCatalog {
    pub registry_url: String,
    pub plugins: Vec<PluginCatalogEntry>,
}

impl PluginCatalog {
    pub fn find(&self, plugin_id: &str) -> Option<&PluginCatalogEntry> {
        self.plugins.iter().find(|p| p.id == plugin_id)
    }

    pub fn find_by_protocol(&self, protocol: ProtocolKind) -> Option<&PluginCatalogEntry> {
        self.plugins
            .iter()
            .find(|p| p.protocols.contains(&protocol))
    }

    /// Parses and validates a plugin catalog from TOML or JSON text.
    pub fn parse_str(raw: &str) -> Result<Self, PluginError> {
        let trimmed = raw.trim();
        let catalog: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)?
        } else {
            toml::from_str(trimmed)?
        };
        catalog.validate()?;
        Ok(catalog)
    }

    /// Serializes this catalog as validated pretty-printed TOML.
    pub fn to_toml_string(&self) -> Result<String, PluginError> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validates all plugin catalog entries, artifact URL schemes, relative entrypoints,
    /// and SHA-256 digests.
    pub fn validate(&self) -> Result<(), PluginError> {
        let mut seen_ids = std::collections::BTreeSet::new();
        for entry in &self.plugins {
            validate_plugin_id(&entry.id)?;
            if !seen_ids.insert(entry.id.as_str()) {
                return Err(PluginError::InvalidManifest(format!(
                    "duplicate plugin id '{}' in catalog",
                    entry.id
                )));
            }
            if entry.name.trim().is_empty() || entry.version.trim().is_empty() {
                return Err(PluginError::InvalidManifest(format!(
                    "catalog entry '{}' must have non-empty name and version",
                    entry.id
                )));
            }
            if entry.protocols.is_empty() || entry.capabilities.is_empty() {
                return Err(PluginError::InvalidManifest(format!(
                    "catalog entry '{}' must declare at least one protocol and capability",
                    entry.id
                )));
            }
            for (target, artifact) in &entry.artifacts {
                if target.trim().is_empty() {
                    return Err(PluginError::InvalidManifest(format!(
                        "catalog entry '{}' has blank target triple",
                        entry.id
                    )));
                }
                let url = artifact.url.trim();
                if !(url.starts_with("https://") || url.starts_with("file://")) {
                    return Err(PluginError::DownloadFailed {
                        url: artifact.url.clone(),
                        detail: "catalog artifact URL must start with 'https://' or 'file://'"
                            .into(),
                    });
                }
                validate_safe_relative_path(&artifact.entrypoint)?;
                validate_sha256_hex(&artifact.sha256)?;
            }
        }
        Ok(())
    }
}

/// Returns the standardized target triple string for the current build target.
pub fn current_target_triple() -> String {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-apple-darwin".to_string(),
        ("x86_64", "macos") => "x86_64-apple-darwin".to_string(),
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu".to_string(),
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu".to_string(),
        ("x86_64", "windows") => "x86_64-pc-windows-msvc".to_string(),
        ("aarch64", "windows") => "aarch64-pc-windows-msvc".to_string(),
        (arch, os) => format!("{arch}-{os}"),
    }
}

/// Lightweight built-in metadata catalog for official `rtermx` protocol plugins (SFTP, SMB, S3).
///
/// None of the heavy protocol SDKs (`russh-sftp`, `smb`, `opendal`) are compiled into the core
/// application; users download and load only the protocol plugins they actually need.
pub fn default_official_catalog() -> PluginCatalog {
    PluginCatalog {
        registry_url: "https://github.com/AyasukaRan/rtermx/releases".to_string(),
        plugins: vec![
            PluginCatalogEntry {
                id: "rtermx-plugin-sftp".to_string(),
                name: "SFTP Protocol Plugin".to_string(),
                version: "0.1.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                description:
                    "SFTP v3 remote file browser & resumable transfer over SSH2 (out-of-process JSON-RPC plugin)"
                        .to_string(),
                author: "AyasukaRan".to_string(),
                license: "MIT".to_string(),
                homepage: Some("https://github.com/AyasukaRan/rtermx".to_string()),
                protocols: vec![ProtocolKind::Sftp],
                capabilities: vec![PluginCapability::RemoteFs],
                planned_crate: "russh-sftp".to_string(),
                estimated_size_kb: 2_800,
                artifacts: BTreeMap::new(),
            },
            PluginCatalogEntry {
                id: "rtermx-plugin-smb".to_string(),
                name: "SMB / CIFS Protocol Plugin".to_string(),
                version: "0.1.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                description:
                    "SMB2/SMB3 LAN & NAS share browsing and file transfer (out-of-process JSON-RPC plugin)"
                        .to_string(),
                author: "AyasukaRan".to_string(),
                license: "MIT".to_string(),
                homepage: Some("https://github.com/AyasukaRan/rtermx".to_string()),
                protocols: vec![ProtocolKind::Smb],
                capabilities: vec![PluginCapability::RemoteFs],
                planned_crate: "smb".to_string(),
                estimated_size_kb: 2_400,
                artifacts: BTreeMap::new(),
            },
            PluginCatalogEntry {
                id: "rtermx-plugin-s3".to_string(),
                name: "S3 Object Storage Plugin".to_string(),
                version: "0.1.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                description:
                    "AWS S3, MinIO, Cloudflare R2, and Aliyun OSS bucket browser & object transfer plugin"
                        .to_string(),
                author: "AyasukaRan".to_string(),
                license: "MIT".to_string(),
                homepage: Some("https://github.com/AyasukaRan/rtermx".to_string()),
                protocols: vec![ProtocolKind::S3],
                capabilities: vec![PluginCapability::RemoteFs],
                planned_crate: "opendal (services-s3)".to_string(),
                estimated_size_kb: 3_500,
                artifacts: BTreeMap::new(),
            },
        ],
    }
}
