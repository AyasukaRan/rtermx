use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use rtermx_core::ProtocolKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    PLUGIN_API_VERSION, PluginCapability, PluginCatalog, PluginCatalogEntry, PluginError,
    PluginManifest, default_official_catalog, validate_plugin_id,
};

const STATE_SCHEMA_VERSION: u32 = 1;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Abstract downloader for on-demand plugin binary installation.
///
/// Desktop builds inject a `file://` + `https://` downloader; unit tests inject deterministic
/// in-memory downloaders without touching the network.
pub trait PluginDownloader: Send + Sync {
    fn download(&self, url: &str) -> Result<Vec<u8>, PluginError>;
}

/// Live health and activation status of an installed or catalog plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginInstallStatus {
    NotInstalled,
    InstalledEnabled,
    InstalledDisabled,
    IncompatibleApi { found: u32, expected: u32 },
    ChecksumMismatch { expected: String, actual: String },
    UnsafePath(String),
    MissingEntrypoint,
}

impl PluginInstallStatus {
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::InstalledEnabled)
    }

    pub const fn is_installed(&self) -> bool {
        !matches!(self, Self::NotInstalled)
    }

    pub fn label(&self) -> String {
        match self {
            Self::NotInstalled => "Not Installed".to_string(),
            Self::InstalledEnabled => "Installed (Enabled)".to_string(),
            Self::InstalledDisabled => "Installed (Disabled)".to_string(),
            Self::IncompatibleApi { found, expected } => {
                format!("Incompatible API v{found} (need v{expected})")
            }
            Self::ChecksumMismatch { .. } => "Checksum Mismatch".to_string(),
            Self::UnsafePath(_) => "Unsafe Path".to_string(),
            Self::MissingEntrypoint => "Missing Binary".to_string(),
        }
    }
}

/// Verified on-disk plugin discovered under the `plugins/` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub install_dir: PathBuf,
    pub entrypoint_path: PathBuf,
    pub enabled: bool,
    pub status: PluginInstallStatus,
}

/// Merged view of a catalog entry and its local installation status for UI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub protocols: Vec<ProtocolKind>,
    pub capabilities: Vec<PluginCapability>,
    pub estimated_size_kb: Option<u64>,
    pub planned_crate: Option<String>,
    pub from_catalog: bool,
    pub status: PluginInstallStatus,
    pub install_dir: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PluginStateFile {
    #[serde(default = "default_state_version")]
    version: u32,
    /// Map of plugin_id -> enabled flag.
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
}

const fn default_state_version() -> u32 {
    STATE_SCHEMA_VERSION
}

/// Manages on-demand discovery, SHA-256 verified installation, enable/disable state,
/// and removal of `rtermx` protocol plugins (SFTP, SMB, S3, and third-party plugins).
#[derive(Debug, Clone)]
pub struct PluginManager {
    plugins_dir: PathBuf,
    state_path: PathBuf,
    catalog: PluginCatalog,
    enabled_flags: BTreeMap<String, bool>,
    installed: BTreeMap<String, InstalledPlugin>,
}

impl PluginManager {
    /// Creates a plugin manager backed by the given `plugins_dir` and `plugins.toml` state path,
    /// initialized with the default official catalog.
    pub fn new(plugins_dir: impl Into<PathBuf>, state_path: impl Into<PathBuf>) -> Self {
        let mut manager = Self {
            plugins_dir: plugins_dir.into(),
            state_path: state_path.into(),
            catalog: default_official_catalog(),
            enabled_flags: BTreeMap::new(),
            installed: BTreeMap::new(),
        };
        let _ = manager.load_state();
        let _ = manager.scan();
        manager
    }

    /// Resolves platform-standard `(plugins_dir, state_path)` for `rtermx`.
    pub fn default_paths() -> Option<(PathBuf, PathBuf)> {
        ProjectDirs::from("io", "AyasukaRan", "rtermx").map(|dirs| {
            (
                dirs.data_local_dir().join("plugins"),
                dirs.config_dir().join("plugins.toml"),
            )
        })
    }

    /// Creates a plugin manager at the platform-standard location (falling back to a temp subdir).
    pub fn load_default() -> Self {
        match Self::default_paths() {
            Some((plugins_dir, state_path)) => Self::new(plugins_dir, state_path),
            None => {
                let base = std::env::temp_dir().join("rtermx-plugins");
                Self::new(base.join("installed"), base.join("plugins.toml"))
            }
        }
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn catalog(&self) -> &PluginCatalog {
        &self.catalog
    }

    pub fn catalog_mut(&mut self) -> &mut PluginCatalog {
        &mut self.catalog
    }

    pub fn set_catalog(&mut self, catalog: PluginCatalog) {
        self.catalog = catalog;
    }

    /// Downloads, parses (TOML or JSON), validates, and activates a remote or local plugin catalog
    /// (`https://...` or `file://...`) so plugins can be installed on demand from updated registries.
    pub fn refresh_catalog_from_url(
        &mut self,
        url: &str,
        downloader: &dyn PluginDownloader,
    ) -> Result<usize, PluginError> {
        let bytes = downloader.download(url)?;
        let raw = String::from_utf8(bytes).map_err(|err| {
            PluginError::InvalidManifest(format!("catalog payload is not valid UTF-8: {err}"))
        })?;
        let catalog = PluginCatalog::parse_str(&raw)?;
        let count = catalog.plugins.len();
        self.catalog = catalog;
        Ok(count)
    }

    /// Rescans `plugins_dir`, validating every `plugin.toml` manifest and verifying every
    /// installed binary's SHA-256 digest on disk.
    pub fn scan(&mut self) -> Result<(), PluginError> {
        self.installed.clear();
        if !self.plugins_dir.exists() {
            return Ok(());
        }

        let entries = fs::read_dir(&self.plugins_dir).map_err(|source| PluginError::Io {
            path: self.plugins_dir.clone(),
            source,
        })?;

        for item in entries {
            let item = item.map_err(|source| PluginError::Io {
                path: self.plugins_dir.clone(),
                source,
            })?;
            let dir = item.path();
            if !dir.is_dir() {
                continue;
            }
            let manifest_path = dir.join("plugin.toml");
            if !manifest_path.is_file() {
                continue;
            }
            let raw = match fs::read_to_string(&manifest_path) {
                Ok(text) => text,
                Err(_) => continue,
            };
            let manifest: PluginManifest = match toml::from_str(&raw) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if manifest.validate().is_err() {
                continue;
            }
            // Enforce strict directory-name == manifest.id binding to prevent plugin ID shadowing
            // or uninstalling an unrelated directory.
            if dir.file_name().and_then(|n| n.to_str()) != Some(manifest.id.as_str()) {
                continue;
            }
            let Ok(entrypoint_path) = manifest.resolve_entrypoint(&dir) else {
                continue;
            };
            let enabled = self
                .enabled_flags
                .get(&manifest.id)
                .copied()
                .unwrap_or(true);
            let status = evaluate_installed_status(&manifest, &dir, &entrypoint_path, enabled);
            self.installed.insert(
                manifest.id.clone(),
                InstalledPlugin {
                    manifest,
                    install_dir: dir,
                    entrypoint_path,
                    enabled,
                    status,
                },
            );
        }
        Ok(())
    }

    /// Returns all installed plugins discovered during the latest scan.
    pub fn installed_plugins(&self) -> Vec<&InstalledPlugin> {
        self.installed.values().collect()
    }

    /// Returns a specific installed plugin by ID.
    pub fn get_installed(&self, plugin_id: &str) -> Option<&InstalledPlugin> {
        self.installed.get(plugin_id)
    }

    /// Returns the first enabled, checksum-verified, API-compatible plugin supporting `protocol`
    /// and `capability`.
    pub fn find_ready_plugin(
        &self,
        protocol: ProtocolKind,
        capability: PluginCapability,
    ) -> Option<&InstalledPlugin> {
        self.installed.values().find(|plugin| {
            plugin.status.is_ready()
                && plugin.manifest.supports_protocol(protocol)
                && plugin.manifest.supports_capability(capability)
        })
    }

    /// Returns merged catalog + installed plugin records for UI rendering.
    pub fn records(&self) -> Vec<PluginRecord> {
        let mut records = Vec::new();
        let mut seen = std::collections::BTreeSet::new();

        for entry in &self.catalog.plugins {
            seen.insert(entry.id.clone());
            let installed = self.installed.get(&entry.id);
            let status = installed
                .map(|p| p.status.clone())
                .unwrap_or(PluginInstallStatus::NotInstalled);
            let version = installed
                .map(|p| p.manifest.version.clone())
                .unwrap_or_else(|| entry.version.clone());
            records.push(PluginRecord {
                id: entry.id.clone(),
                name: entry.name.clone(),
                version,
                description: entry.description.clone(),
                protocols: entry.protocols.clone(),
                capabilities: entry.capabilities.clone(),
                estimated_size_kb: Some(entry.estimated_size_kb),
                planned_crate: Some(entry.planned_crate.clone()),
                from_catalog: true,
                status,
                install_dir: installed.map(|p| p.install_dir.clone()),
            });
        }

        for (id, installed) in &self.installed {
            if seen.contains(id) {
                continue;
            }
            records.push(PluginRecord {
                id: installed.manifest.id.clone(),
                name: installed.manifest.name.clone(),
                version: installed.manifest.version.clone(),
                description: installed.manifest.description.clone(),
                protocols: installed.manifest.protocols.clone(),
                capabilities: installed.manifest.capabilities.clone(),
                estimated_size_kb: None,
                planned_crate: None,
                from_catalog: false,
                status: installed.status.clone(),
                install_dir: Some(installed.install_dir.clone()),
            });
        }

        records
    }

    /// Downloads, verifies SHA-256 checksum, and installs a catalog plugin on demand.
    pub fn install_from_catalog(
        &mut self,
        plugin_id: &str,
        target_triple: &str,
        downloader: &dyn PluginDownloader,
    ) -> Result<InstalledPlugin, PluginError> {
        let entry: PluginCatalogEntry = self
            .catalog
            .find(plugin_id)
            .cloned()
            .ok_or_else(|| PluginError::NotFound(plugin_id.to_string()))?;

        let artifact =
            entry
                .artifacts
                .get(target_triple)
                .ok_or_else(|| PluginError::TargetUnsupported {
                    plugin_id: entry.id.clone(),
                    target: target_triple.to_string(),
                })?;

        let manifest = entry.to_manifest(artifact);
        let bytes = downloader.download(&artifact.url)?;
        self.install_raw_plugin(manifest, &bytes)
    }

    /// Installs a plugin from a local directory containing `plugin.toml` and its declared binary,
    /// verifying manifest safety, symlink containment, API compatibility, and SHA-256 digest
    /// before installing.
    pub fn install_from_local_dir(
        &mut self,
        source_dir: impl AsRef<Path>,
    ) -> Result<InstalledPlugin, PluginError> {
        let source_dir = source_dir.as_ref();
        let canon_src = fs::canonicalize(source_dir).map_err(|source| PluginError::Io {
            path: source_dir.to_path_buf(),
            source,
        })?;
        let manifest_path = canon_src.join("plugin.toml");
        let raw = fs::read_to_string(&manifest_path).map_err(|source| PluginError::Io {
            path: manifest_path.clone(),
            source,
        })?;
        let manifest: PluginManifest = toml::from_str(&raw)?;
        manifest.validate()?;
        let source_bin = manifest.resolve_entrypoint(&canon_src)?;
        let canon_bin = fs::canonicalize(&source_bin).map_err(|source| PluginError::Io {
            path: source_bin.clone(),
            source,
        })?;
        if !canon_bin.starts_with(&canon_src) {
            return Err(PluginError::UnsafePath(format!(
                "local plugin '{}' entrypoint '{}' escapes source directory '{}'",
                manifest.id,
                canon_bin.display(),
                canon_src.display()
            )));
        }
        let bytes = fs::read(&canon_bin).map_err(|source| PluginError::Io {
            path: canon_bin,
            source,
        })?;
        self.install_raw_plugin(manifest, &bytes)
    }

    /// Verifies manifest, API compatibility, and binary SHA-256, then installs the plugin
    /// atomically into `plugins_dir/<plugin_id>/`.
    pub fn install_raw_plugin(
        &mut self,
        manifest: PluginManifest,
        binary_bytes: &[u8],
    ) -> Result<InstalledPlugin, PluginError> {
        manifest.validate()?;
        if !manifest.is_api_compatible() {
            return Err(PluginError::IncompatibleApi {
                plugin_id: manifest.id.clone(),
                found: manifest.api_version,
                expected: PLUGIN_API_VERSION,
            });
        }

        let actual_sha = compute_sha256_hex(binary_bytes);
        if actual_sha != manifest.checksum_sha256 {
            return Err(PluginError::ChecksumMismatch {
                plugin_id: manifest.id.clone(),
                expected: manifest.checksum_sha256.clone(),
                actual: actual_sha,
            });
        }

        let install_dir = self.plugins_dir.join(&manifest.id);
        let entrypoint_path = manifest.resolve_entrypoint(&install_dir)?;

        // Clean up any stale previous entrypoint if upgrading to a different relative path.
        if let Some(prev) = self.installed.get(&manifest.id)
            && prev.entrypoint_path != entrypoint_path
            && prev.entrypoint_path.exists()
        {
            let _ = fs::remove_file(&prev.entrypoint_path);
        }

        if let Some(parent) = entrypoint_path.parent() {
            fs::create_dir_all(parent).map_err(|source| PluginError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_bin = entrypoint_path.with_file_name(format!(
            ".{}.tmp-{}-{seq}",
            entrypoint_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("plugin"),
            std::process::id()
        ));
        fs::write(&tmp_bin, binary_bytes).map_err(|source| PluginError::Io {
            path: tmp_bin.clone(),
            source,
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755));
        }

        fs::rename(&tmp_bin, &entrypoint_path).map_err(|source| {
            let _ = fs::remove_file(&tmp_bin);
            PluginError::Io {
                path: entrypoint_path.clone(),
                source,
            }
        })?;

        let manifest_path = install_dir.join("plugin.toml");
        let manifest_toml = toml::to_string_pretty(&manifest)?;
        let manifest_seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_manifest = install_dir.join(format!(
            ".plugin.toml.tmp-{}-{manifest_seq}",
            std::process::id()
        ));
        fs::write(&tmp_manifest, manifest_toml).map_err(|source| PluginError::Io {
            path: tmp_manifest.clone(),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_manifest, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp_manifest, &manifest_path).map_err(|source| {
            let _ = fs::remove_file(&tmp_manifest);
            PluginError::Io {
                path: manifest_path,
                source,
            }
        })?;

        self.enabled_flags.insert(manifest.id.clone(), true);
        self.save_state()?;

        let installed = InstalledPlugin {
            status: PluginInstallStatus::InstalledEnabled,
            enabled: true,
            entrypoint_path,
            install_dir,
            manifest,
        };
        self.installed
            .insert(installed.manifest.id.clone(), installed.clone());
        Ok(installed)
    }

    /// Enables or disables an installed plugin and persists the change.
    ///
    /// Enabling refuses to activate a plugin whose binary is missing, tampered, API-incompatible,
    /// or escapes its install directory via symlink.
    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool) -> Result<(), PluginError> {
        validate_plugin_id(plugin_id)?;
        let plugin = self
            .installed
            .get_mut(plugin_id)
            .ok_or_else(|| PluginError::NotFound(plugin_id.to_string()))?;

        let status = evaluate_installed_status(
            &plugin.manifest,
            &plugin.install_dir,
            &plugin.entrypoint_path,
            enabled,
        );
        if enabled {
            match &status {
                PluginInstallStatus::InstalledEnabled => {}
                PluginInstallStatus::IncompatibleApi { found, expected } => {
                    plugin.status = status.clone();
                    return Err(PluginError::IncompatibleApi {
                        plugin_id: plugin.manifest.id.clone(),
                        found: *found,
                        expected: *expected,
                    });
                }
                PluginInstallStatus::ChecksumMismatch { expected, actual } => {
                    let err = PluginError::ChecksumMismatch {
                        plugin_id: plugin.manifest.id.clone(),
                        expected: expected.clone(),
                        actual: actual.clone(),
                    };
                    plugin.status = status;
                    return Err(err);
                }
                PluginInstallStatus::UnsafePath(detail) => {
                    let err = PluginError::UnsafePath(detail.clone());
                    plugin.status = status;
                    return Err(err);
                }
                PluginInstallStatus::MissingEntrypoint => {
                    let path = plugin.entrypoint_path.clone();
                    plugin.status = status;
                    return Err(PluginError::Io {
                        path,
                        source: std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "plugin entrypoint binary is missing",
                        ),
                    });
                }
                PluginInstallStatus::NotInstalled | PluginInstallStatus::InstalledDisabled => {}
            }
        }

        plugin.enabled = enabled;
        plugin.status = status;
        self.enabled_flags.insert(plugin_id.to_string(), enabled);
        self.save_state()
    }

    /// Uninstalls a plugin directory safely and removes its saved activation state.
    pub fn uninstall(&mut self, plugin_id: &str) -> Result<(), PluginError> {
        validate_plugin_id(plugin_id)?;
        let removed = self
            .installed
            .remove(plugin_id)
            .ok_or_else(|| PluginError::NotFound(plugin_id.to_string()))?;
        if removed.install_dir.exists() {
            fs::remove_dir_all(&removed.install_dir).map_err(|source| PluginError::Io {
                path: removed.install_dir,
                source,
            })?;
        }
        self.enabled_flags.remove(plugin_id);
        self.save_state()
    }

    /// Re-verifies an installed plugin's activation state, entrypoint existence, canonical path
    /// containment (preventing symlink escapes), API version, and SHA-256 digest right before
    /// spawning it.
    pub fn verify_before_spawn(&self, plugin_id: &str) -> Result<InstalledPlugin, PluginError> {
        let plugin = self
            .installed
            .get(plugin_id)
            .ok_or_else(|| PluginError::NotFound(plugin_id.to_string()))?;
        if !plugin.enabled {
            return Err(PluginError::Disabled(plugin.manifest.id.clone()));
        }
        if !plugin.manifest.is_api_compatible() {
            return Err(PluginError::IncompatibleApi {
                plugin_id: plugin.manifest.id.clone(),
                found: plugin.manifest.api_version,
                expected: PLUGIN_API_VERSION,
            });
        }
        let canon_dir =
            fs::canonicalize(&plugin.install_dir).map_err(|source| PluginError::Io {
                path: plugin.install_dir.clone(),
                source,
            })?;
        let canon_entry =
            fs::canonicalize(&plugin.entrypoint_path).map_err(|source| PluginError::Io {
                path: plugin.entrypoint_path.clone(),
                source,
            })?;
        if !canon_entry.starts_with(&canon_dir) {
            return Err(PluginError::UnsafePath(format!(
                "plugin '{}' entrypoint '{}' escapes install directory '{}'",
                plugin.manifest.id,
                canon_entry.display(),
                canon_dir.display()
            )));
        }
        let actual = compute_file_sha256_hex(&canon_entry)?;
        if actual != plugin.manifest.checksum_sha256 {
            return Err(PluginError::ChecksumMismatch {
                plugin_id: plugin.manifest.id.clone(),
                expected: plugin.manifest.checksum_sha256.clone(),
                actual,
            });
        }
        let mut verified = plugin.clone();
        verified.install_dir = canon_dir;
        verified.entrypoint_path = canon_entry;
        Ok(verified)
    }

    fn load_state(&mut self) -> Result<(), PluginError> {
        if !self.state_path.exists() {
            return Ok(());
        }
        let raw = fs::read_to_string(&self.state_path).map_err(|source| PluginError::Io {
            path: self.state_path.clone(),
            source,
        })?;
        let parsed: PluginStateFile = toml::from_str(&raw)?;
        self.enabled_flags = parsed.enabled;
        Ok(())
    }

    fn save_state(&self) -> Result<(), PluginError> {
        if let Some(parent) = self.state_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| PluginError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let state = PluginStateFile {
            version: STATE_SCHEMA_VERSION,
            enabled: self.enabled_flags.clone(),
        };
        let encoded = toml::to_string_pretty(&state)?;
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self
            .state_path
            .with_file_name(format!(".plugins.toml.tmp-{}-{seq}", std::process::id()));
        fs::write(&tmp_path, encoded).map_err(|source| PluginError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp_path, &self.state_path).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            PluginError::Io {
                path: self.state_path.clone(),
                source,
            }
        })?;
        Ok(())
    }
}

fn evaluate_installed_status(
    manifest: &PluginManifest,
    install_dir: &Path,
    entrypoint_path: &Path,
    enabled: bool,
) -> PluginInstallStatus {
    if !manifest.is_api_compatible() {
        return PluginInstallStatus::IncompatibleApi {
            found: manifest.api_version,
            expected: PLUGIN_API_VERSION,
        };
    }
    if !entrypoint_path.is_file() {
        return PluginInstallStatus::MissingEntrypoint;
    }
    let Ok(canon_dir) = fs::canonicalize(install_dir) else {
        return PluginInstallStatus::MissingEntrypoint;
    };
    let Ok(canon_entry) = fs::canonicalize(entrypoint_path) else {
        return PluginInstallStatus::MissingEntrypoint;
    };
    if !canon_entry.starts_with(&canon_dir) {
        return PluginInstallStatus::UnsafePath(format!(
            "entrypoint '{}' escapes install directory '{}'",
            canon_entry.display(),
            canon_dir.display()
        ));
    }
    match compute_file_sha256_hex(&canon_entry) {
        Ok(actual) if actual == manifest.checksum_sha256 => {
            if enabled {
                PluginInstallStatus::InstalledEnabled
            } else {
                PluginInstallStatus::InstalledDisabled
            }
        }
        Ok(actual) => PluginInstallStatus::ChecksumMismatch {
            expected: manifest.checksum_sha256.clone(),
            actual,
        },
        Err(_) => PluginInstallStatus::MissingEntrypoint,
    }
}

/// Computes the lowercase hex SHA-256 digest of a byte slice.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn compute_file_sha256_hex(path: &Path) -> Result<String, PluginError> {
    let bytes = fs::read(path).map_err(|source| PluginError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(compute_sha256_hex(&bytes))
}
