use std::sync::Arc;

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, ProtocolError, ProtocolKind, RemoteFs, ShellSession,
    TerminalSize,
};
use rtermx_plugins::{
    PluginCapability, PluginManager, RemoteFsProvider, ShellProvider, default_official_catalog,
};

/// Implementation & delivery model of each protocol backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendStatus {
    /// Built directly into `rtermx` and ready to use.
    BuiltInReady,
    /// Core protocol whose embedded client is planned next (note: SSH can already hand off to
    /// local custom terminals like Ghostty on desktop).
    CorePlanned {
        planned_crate: &'static str,
        summary: &'static str,
    },
    /// Delivered as an on-demand plugin so the core app stays lightweight.
    PluginManaged {
        plugin_id: String,
        planned_crate: String,
        summary: String,
        installed_and_ready: bool,
    },
}

/// Metadata describing a protocol supported by `rtermx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolDescriptor {
    pub kind: ProtocolKind,
    pub status: BackendStatus,
}

/// Returns static capability metadata for a protocol (assuming no plugins installed yet).
pub fn describe_protocol(kind: ProtocolKind) -> ProtocolDescriptor {
    describe_protocol_internal(kind, None)
}

/// Returns live capability metadata for a protocol, reflecting installed & enabled plugins.
pub fn describe_protocol_with_plugins(
    kind: ProtocolKind,
    plugins: &PluginManager,
) -> ProtocolDescriptor {
    describe_protocol_internal(kind, Some(plugins))
}

fn describe_protocol_internal(
    kind: ProtocolKind,
    plugins: Option<&PluginManager>,
) -> ProtocolDescriptor {
    let status = match kind {
        ProtocolKind::LocalTerminal => BackendStatus::BuiltInReady,
        ProtocolKind::Ssh => BackendStatus::CorePlanned {
            planned_crate: "russh",
            summary: "External terminal handoff (e.g. Ghostty) active; embedded russh SSH2 shell planned next",
        },
        ProtocolKind::Sftp | ProtocolKind::Smb | ProtocolKind::S3 => {
            let catalog = plugins
                .map(|m| m.catalog().clone())
                .unwrap_or_else(default_official_catalog);
            let entry = catalog.find_by_protocol(kind);
            let plugin_id = entry
                .map(|e| e.id.clone())
                .or_else(|| kind.official_plugin_id().map(ToString::to_string))
                .unwrap_or_else(|| format!("rtermx-plugin-{}", kind.scheme()));
            let planned_crate = entry
                .map(|e| e.planned_crate.clone())
                .unwrap_or_else(|| "plugin".to_string());
            let summary = entry
                .map(|e| e.description.clone())
                .unwrap_or_else(|| format!("On-demand {} protocol plugin", kind.display_name()));
            let installed_and_ready = plugins.is_some_and(|mgr| {
                mgr.find_ready_plugin(kind, PluginCapability::RemoteFs)
                    .is_some()
            });
            BackendStatus::PluginManaged {
                plugin_id,
                planned_crate,
                summary,
                installed_and_ready,
            }
        }
    };
    ProtocolDescriptor { kind, status }
}

/// Extensible runtime registry that dispatches shell and remote-filesystem connection requests
/// to built-in providers (such as desktop PTY) and dynamically loaded protocol plugins
/// (such as SFTP, SMB, and S3 plugins).
#[derive(Default)]
pub struct ProtocolRegistry {
    shell_providers: Vec<Arc<dyn ShellProvider>>,
    fs_providers: Vec<Arc<dyn RemoteFsProvider>>,
}

impl ProtocolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_shell_provider(&mut self, provider: Arc<dyn ShellProvider>) {
        self.shell_providers.push(provider);
    }

    pub fn register_remote_fs_provider(&mut self, provider: Arc<dyn RemoteFsProvider>) {
        self.fs_providers.push(provider);
    }

    /// Opens an interactive shell session via a registered [`ShellProvider`].
    pub fn open_shell_session(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError> {
        profile
            .validate()
            .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

        let kind = profile.kind();
        if !kind.supports_shell() {
            return Err(ProtocolError::InvalidConfig(format!(
                "{kind} does not provide an interactive shell session"
            )));
        }

        for provider in &self.shell_providers {
            if provider.supports_protocol(kind) {
                return provider.open_shell(profile, size, wake);
            }
        }

        match &profile.config {
            ConnectionConfig::LocalTerminal(_) => Err(ProtocolError::Other(
                "no local PTY shell provider registered on this platform".into(),
            )),
            ConnectionConfig::Ssh(_) => Err(ProtocolError::NotYetImplemented {
                protocol: ProtocolKind::Ssh,
                endpoint: profile.endpoint_summary(),
                planned_backend: "russh",
            }),
            other => Err(ProtocolError::InvalidConfig(format!(
                "{} does not provide an interactive shell session",
                other.kind()
            ))),
        }
    }

    /// Opens a remote filesystem session via an installed plugin or registered [`RemoteFsProvider`].
    pub fn open_remote_fs(
        &self,
        profile: &ConnectionProfile,
    ) -> Result<Box<dyn RemoteFs>, ProtocolError> {
        profile
            .validate()
            .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

        let kind = profile.kind();
        if !kind.supports_filesystem() {
            return Err(ProtocolError::InvalidConfig(format!(
                "{kind} is not a remote filesystem protocol"
            )));
        }

        for provider in &self.fs_providers {
            if provider.supports_protocol(kind) {
                return provider.open_remote_fs(profile);
            }
        }

        let plugin_id = kind
            .official_plugin_id()
            .unwrap_or("rtermx-plugin")
            .to_string();
        let desc = describe_protocol(kind);
        let summary = match desc.status {
            BackendStatus::PluginManaged { summary, .. } => summary,
            _ => format!("{} plugin", kind.display_name()),
        };
        Err(ProtocolError::PluginRequired {
            protocol: kind,
            plugin_id,
            endpoint: profile.endpoint_summary(),
            summary,
        })
    }
}
