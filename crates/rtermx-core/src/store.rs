use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::{
    ConnectionConfig, ConnectionProfile, CoreError, ExternalTerminalProfile, LocalTerminalConfig,
    ProtocolKind, TerminalBackendKind, TerminalTarget, builtin_terminal_presets,
};

const CONFIG_SCHEMA_VERSION: u32 = 1;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
struct PersistedConfig {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default)]
    profiles: Vec<ConnectionProfile>,
}

const fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

/// Manages saved connection profiles with optional TOML disk persistence.
#[derive(Debug, Clone, Default)]
pub struct ProfileStore {
    profiles: Vec<ConnectionProfile>,
    path: Option<PathBuf>,
}

impl ProfileStore {
    /// Creates an empty in-memory profile store (useful for tests).
    pub fn new_in_memory() -> Self {
        Self {
            profiles: Vec::new(),
            path: None,
        }
    }

    /// Creates an in-memory store seeded with a starter Local Terminal profile.
    pub fn with_starter_profiles() -> Self {
        let mut store = Self::new_in_memory();
        let _ = store.add(ConnectionProfile::new(
            "local-default",
            "Local Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
        ));
        store
    }

    /// Resolves the platform-standard configuration file path for `rtermx`.
    pub fn default_config_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "AyasukaRan", "rtermx")
            .map(|dirs| dirs.config_dir().join("connections.toml"))
    }

    /// Loads profiles from `path` if it exists; otherwise initializes a starter store bound to `path`.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        if path.exists() {
            Self::load_from_path(path)
        } else {
            let mut store = Self::with_starter_profiles();
            store.path = Some(path);
            Ok(store)
        }
    }

    /// Loads and validates profiles from a TOML file.
    pub fn load_from_path(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        let raw = fs::read_to_string(&path).map_err(|source| CoreError::Io {
            path: path.clone(),
            source,
        })?;
        let parsed: PersistedConfig = toml::from_str(&raw)?;

        let mut store = Self {
            profiles: Vec::with_capacity(parsed.profiles.len()),
            path: Some(path),
        };
        for profile in parsed.profiles {
            store.add(profile)?;
        }
        Ok(store)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn profiles(&self) -> &[ConnectionProfile] {
        &self.profiles
    }

    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&ConnectionProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Adds a validated profile; rejects duplicate IDs.
    pub fn add(&mut self, profile: ConnectionProfile) -> Result<(), CoreError> {
        profile.validate()?;
        if self.profiles.iter().any(|p| p.id == profile.id) {
            return Err(CoreError::DuplicateId(profile.id));
        }
        self.profiles.push(profile);
        Ok(())
    }

    /// Inserts a new profile or updates an existing one with the same ID.
    pub fn upsert(&mut self, profile: ConnectionProfile) -> Result<(), CoreError> {
        profile.validate()?;
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
        Ok(())
    }

    /// Removes a profile by ID.
    pub fn remove(&mut self, id: &str) -> Result<ConnectionProfile, CoreError> {
        let idx = self
            .profiles
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| CoreError::ProfileNotFound(id.to_string()))?;
        Ok(self.profiles.remove(idx))
    }

    /// Filters profiles by optional protocol and case-insensitive search query.
    pub fn filter(&self, protocol: Option<ProtocolKind>, query: &str) -> Vec<&ConnectionProfile> {
        let needle = query.trim().to_ascii_lowercase();
        self.profiles
            .iter()
            .filter(|profile| protocol.is_none_or(|kind| profile.kind() == kind))
            .filter(|profile| {
                if needle.is_empty() {
                    return true;
                }
                profile.name.to_ascii_lowercase().contains(&needle)
                    || profile
                        .endpoint_summary()
                        .to_ascii_lowercase()
                        .contains(&needle)
                    || profile
                        .group
                        .as_deref()
                        .is_some_and(|g| g.to_ascii_lowercase().contains(&needle))
                    || profile
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&needle))
            })
            .collect()
    }

    /// Generates a unique profile ID based on a prefix and human name.
    pub fn next_unique_id(&self, kind: ProtocolKind, name: &str) -> String {
        let mut base = String::from(kind.scheme());
        base.push('-');
        let mut last_dash = true;
        for ch in name.chars() {
            if ch.is_ascii_alphanumeric() {
                base.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash {
                base.push('-');
                last_dash = true;
            }
        }
        let base = base.trim_end_matches('-');
        let base = if base == kind.scheme() {
            format!("{}-conn", kind.scheme())
        } else {
            base.to_string()
        };

        if self.get(&base).is_none() {
            return base;
        }
        for n in 2..=10_000 {
            let candidate = format!("{base}-{n}");
            if self.get(&candidate).is_none() {
                return candidate;
            }
        }
        format!("{base}-overflow")
    }

    /// Persists the store to its configured path (no-op if in-memory).
    pub fn save(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.path {
            self.save_to_path(path)?;
        }
        Ok(())
    }

    /// Atomically writes the store as TOML to `path`.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        let persisted = PersistedConfig {
            version: CONFIG_SCHEMA_VERSION,
            profiles: self.profiles.clone(),
        };
        write_toml_atomic(path.as_ref(), &persisted, "connections.toml")
    }
}

/// Application-wide user settings persisted alongside connection profiles (`settings.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Global default terminal target (`Embedded` or an external/custom terminal such as `ghostty`).
    #[serde(default)]
    pub default_terminal: TerminalTarget,
    /// Preferred embedded terminal emulator engine.
    #[serde(default)]
    pub embedded_backend: TerminalBackendKind,
    /// Dark theme preference.
    #[serde(default = "default_dark_mode")]
    pub dark_mode: bool,
    /// Embedded terminal font family.
    #[serde(default = "default_font_family")]
    pub embedded_font_family: String,
    /// Embedded terminal font size in logical pixels.
    #[serde(default = "default_font_size")]
    pub embedded_font_size: f32,
    /// User-defined custom terminals or customized overrides of built-in terminal presets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_terminals: Vec<ExternalTerminalProfile>,
}

const fn default_dark_mode() -> bool {
    true
}

fn default_font_family() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".to_string()
    } else if cfg!(target_os = "windows") {
        "Consolas".to_string()
    } else {
        // Use a concrete monospace family rather than CSS generic "monospace" because GPUI's
        // Linux CosmicTextSystem matches literal fontdb family names and otherwise falls back
        // to proportional UI sans-serif fonts.
        "DejaVu Sans Mono".to_string()
    }
}

const fn default_font_size() -> f32 {
    13.0
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            default_terminal: TerminalTarget::Embedded,
            embedded_backend: TerminalBackendKind::Vt100,
            dark_mode: true,
            embedded_font_family: default_font_family(),
            embedded_font_size: default_font_size(),
            custom_terminals: Vec::new(),
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.default_terminal.validate()?;
        if self.embedded_font_family.trim().is_empty() {
            return Err(CoreError::Validation(
                "embedded font family cannot be empty".into(),
            ));
        }
        if !(8.0..=36.0).contains(&self.embedded_font_size) {
            return Err(CoreError::Validation(
                "embedded font size must be between 8 and 36".into(),
            ));
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        for terminal in &self.custom_terminals {
            terminal.validate()?;
            if !seen_ids.insert(terminal.id.as_str()) {
                return Err(CoreError::Validation(format!(
                    "duplicate custom terminal id '{}'",
                    terminal.id
                )));
            }
        }
        Ok(())
    }

    /// Returns all available external terminals: built-in OS presets merged with user custom
    /// terminals (user definitions with a matching ID override the built-in preset).
    pub fn all_terminals(&self) -> Vec<ExternalTerminalProfile> {
        let mut merged = builtin_terminal_presets();
        for custom in &self.custom_terminals {
            if let Some(slot) = merged.iter_mut().find(|t| t.id == custom.id) {
                *slot = custom.clone();
            } else {
                merged.push(custom.clone());
            }
        }
        merged
    }

    /// Finds an external terminal profile by ID across custom definitions and built-in presets.
    pub fn find_terminal(&self, id: &str) -> Option<ExternalTerminalProfile> {
        if let Some(custom) = self.custom_terminals.iter().find(|t| t.id == id) {
            return Some(custom.clone());
        }
        builtin_terminal_presets().into_iter().find(|t| t.id == id)
    }

    /// Resolves the effective terminal target given an optional per-profile override.
    pub fn resolve_effective_terminal(
        &self,
        override_target: Option<&TerminalTarget>,
    ) -> TerminalTarget {
        override_target
            .cloned()
            .unwrap_or_else(|| self.default_terminal.clone())
    }
}

/// Manages [`AppSettings`] with optional atomic TOML disk persistence.
#[derive(Debug, Clone, Default)]
pub struct SettingsStore {
    settings: AppSettings,
    path: Option<PathBuf>,
}

impl SettingsStore {
    pub fn new_in_memory() -> Self {
        Self {
            settings: AppSettings::default(),
            path: None,
        }
    }

    /// Resolves the platform-standard `settings.toml` path for `rtermx`.
    pub fn default_settings_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "AyasukaRan", "rtermx")
            .map(|dirs| dirs.config_dir().join("settings.toml"))
    }

    /// Loads settings from `path` if it exists; otherwise returns defaults bound to `path`.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        if path.exists() {
            Self::load_from_path(path)
        } else {
            Ok(Self {
                settings: AppSettings::default(),
                path: Some(path),
            })
        }
    }

    pub fn load_from_path(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        let raw = fs::read_to_string(&path).map_err(|source| CoreError::Io {
            path: path.clone(),
            source,
        })?;
        let settings: AppSettings = toml::from_str(&raw)?;
        settings.validate()?;
        Ok(Self {
            settings,
            path: Some(path),
        })
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut AppSettings {
        &mut self.settings
    }

    pub fn set_default_terminal(&mut self, target: TerminalTarget) -> Result<(), CoreError> {
        target.validate()?;
        self.settings.default_terminal = target;
        Ok(())
    }

    pub fn upsert_custom_terminal(
        &mut self,
        mut terminal: ExternalTerminalProfile,
    ) -> Result<(), CoreError> {
        terminal.builtin = false;
        terminal.validate()?;
        if let Some(existing) = self
            .settings
            .custom_terminals
            .iter_mut()
            .find(|t| t.id == terminal.id)
        {
            *existing = terminal;
        } else {
            self.settings.custom_terminals.push(terminal);
        }
        Ok(())
    }

    pub fn remove_custom_terminal(
        &mut self,
        id: &str,
    ) -> Result<ExternalTerminalProfile, CoreError> {
        let idx = self
            .settings
            .custom_terminals
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| CoreError::TerminalNotFound(id.to_string()))?;
        let removed = self.settings.custom_terminals.remove(idx);
        if self.settings.default_terminal.external_id() == Some(id)
            && self.settings.find_terminal(id).is_none()
        {
            self.settings.default_terminal = TerminalTarget::Embedded;
        }
        Ok(removed)
    }

    pub fn save(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.path {
            self.save_to_path(path)?;
        }
        Ok(())
    }

    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        self.settings.validate()?;
        write_toml_atomic(path.as_ref(), &self.settings, "settings.toml")
    }
}

fn write_toml_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    fallback_name: &str,
) -> Result<(), CoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let encoded = toml::to_string_pretty(value)?;
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp-{}-{seq}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(fallback_name),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, encoded).map_err(|source| CoreError::Io {
        path: tmp_path.clone(),
        source,
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    fs::rename(&tmp_path, path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        CoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{S3Config, SftpConfig, SmbConfig, SshConfig};

    fn unique_temp_file(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rtermx-test-{name}-{}-{nanos}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn roundtrip_toml_persistence_all_protocols() {
        let path = unique_temp_file("roundtrip");
        let mut store = ProfileStore::new_in_memory();
        store
            .add(ConnectionProfile::new(
                "local-1",
                "Dev Shell",
                ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "ssh-1",
                "Prod Bastion",
                ConnectionConfig::Ssh(SshConfig {
                    host: "10.0.1.10".into(),
                    port: 2222,
                    username: "ops".into(),
                    ..SshConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "sftp-1",
                "Assets SFTP",
                ConnectionConfig::Sftp(SftpConfig {
                    host: "files.internal".into(),
                    port: 22,
                    username: "deploy".into(),
                    remote_path: "/srv/www".into(),
                    ..SftpConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "smb-1",
                "Office NAS",
                ConnectionConfig::Smb(SmbConfig {
                    host: "nas.local".into(),
                    port: 445,
                    share: "shared".into(),
                    ..SmbConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "s3-1",
                "Archive Bucket",
                ConnectionConfig::S3(S3Config {
                    endpoint: Some("https://minio.local:9000".into()),
                    region: "us-east-1".into(),
                    bucket: "archives".into(),
                    prefix: "logs/".into(),
                    force_path_style: true,
                    ..S3Config::default()
                }),
            ))
            .unwrap();

        store.save_to_path(&path).unwrap();
        let reloaded = ProfileStore::load_from_path(&path).unwrap();
        assert_eq!(reloaded.profiles(), store.profiles());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn store_crud_and_filtering() {
        let mut store = ProfileStore::with_starter_profiles();
        assert_eq!(store.len(), 1);

        let ssh = ConnectionProfile {
            id: "ssh-prod".into(),
            name: "Production API".into(),
            group: Some("Cloud".into()),
            tags: vec!["linux".into(), "bastion".into()],
            notes: String::new(),
            config: ConnectionConfig::Ssh(SshConfig {
                host: "api.prod.local".into(),
                port: 22,
                username: "ubuntu".into(),
                ..SshConfig::default()
            }),
        };
        store.add(ssh.clone()).unwrap();
        assert!(matches!(store.add(ssh), Err(CoreError::DuplicateId(_))));

        assert_eq!(store.filter(Some(ProtocolKind::Ssh), "").len(), 1);
        assert_eq!(store.filter(Some(ProtocolKind::S3), "").len(), 0);
        assert_eq!(store.filter(None, "BASTION").len(), 1);
        assert_eq!(store.filter(None, "cloud").len(), 1);
        assert_eq!(store.filter(None, "api.prod").len(), 1);

        let dup_id = store.next_unique_id(ProtocolKind::Ssh, "Prod");
        assert_eq!(dup_id, "ssh-prod-2");

        let removed = store.remove("ssh-prod").unwrap();
        assert_eq!(removed.id, "ssh-prod");
        assert!(matches!(
            store.remove("ssh-prod"),
            Err(CoreError::ProfileNotFound(_))
        ));
    }

    #[test]
    fn load_rejects_corrupt_and_duplicate_toml() {
        let bad_path = unique_temp_file("corrupt");
        fs::write(&bad_path, "not valid toml === [").unwrap();
        assert!(matches!(
            ProfileStore::load_from_path(&bad_path),
            Err(CoreError::TomlDeserialize(_))
        ));
        let _ = fs::remove_file(&bad_path);

        let dup_path = unique_temp_file("duplicate");
        fs::write(
            &dup_path,
            r#"
version = 1

[[profiles]]
id = "dup-1"
name = "First"
[profiles.config]
protocol = "local_terminal"

[[profiles]]
id = "dup-1"
name = "Second"
[profiles.config]
protocol = "local_terminal"
"#,
        )
        .unwrap();
        assert!(matches!(
            ProfileStore::load_from_path(&dup_path),
            Err(CoreError::DuplicateId(_))
        ));
        let _ = fs::remove_file(&dup_path);
    }

    #[test]
    fn settings_store_roundtrip_and_custom_terminal_override() {
        let path = unique_temp_file("settings");
        let mut store = SettingsStore::new_in_memory();
        assert_eq!(store.settings().default_terminal, TerminalTarget::Embedded);

        let mut custom_term = ExternalTerminalProfile::custom(
            "my-ghostty",
            "My Custom Ghostty",
            "/opt/ghostty/bin/ghostty",
        );
        custom_term.working_dir_args = vec!["--working-directory={cwd}".into()];
        custom_term.exec_args = vec!["-e".into()];

        store.upsert_custom_terminal(custom_term.clone()).unwrap();
        store
            .set_default_terminal(TerminalTarget::external("my-ghostty"))
            .unwrap();
        store.save_to_path(&path).unwrap();

        let mut reloaded = SettingsStore::load_from_path(&path).unwrap();
        assert_eq!(
            reloaded.settings().default_terminal,
            TerminalTarget::external("my-ghostty")
        );
        assert_eq!(
            reloaded.settings().find_terminal("my-ghostty"),
            Some(custom_term)
        );
        assert_eq!(
            reloaded.settings().resolve_effective_terminal(None),
            TerminalTarget::external("my-ghostty")
        );
        assert_eq!(
            reloaded
                .settings()
                .resolve_effective_terminal(Some(&TerminalTarget::Embedded)),
            TerminalTarget::Embedded
        );

        // Removing the custom terminal resets default back to Embedded if no preset shares that ID.
        reloaded.remove_custom_terminal("my-ghostty").unwrap();
        assert_eq!(
            reloaded.settings().default_terminal,
            TerminalTarget::Embedded
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn settings_validation_rejects_duplicate_custom_terminals_and_blank_font() {
        let mut settings = AppSettings {
            embedded_font_family: "   ".into(),
            ..AppSettings::default()
        };
        assert!(settings.validate().is_err());

        settings.embedded_font_family = default_font_family();
        let t1 = ExternalTerminalProfile::custom("dup-term", "One", "/usr/bin/a");
        let t2 = ExternalTerminalProfile::custom("dup-term", "Two", "/usr/bin/b");
        settings.custom_terminals = vec![t1, t2];
        assert!(settings.validate().is_err());
    }
}
