use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rtermx_core::{FileEntry, FileKind, ProtocolError, ProtocolKind, RemoteFs};

/// Local filesystem backend implementing [`RemoteFs`].
///
/// Used both for standalone local browsing and as the local pane in future dual-pane
/// SFTP / SMB / S3 transfer workflows.
#[derive(Debug, Clone)]
pub struct LocalFs {
    root: PathBuf,
}

impl LocalFs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Creates a `LocalFs` rooted at the user's home directory, falling back to current dir.
    pub fn user_home() -> Self {
        let root = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        Self { root }
    }

    /// Computes the parent directory of `path`, if any.
    pub fn parent_path(path: &str) -> Option<String> {
        let p = Path::new(path);
        p.parent().map(|parent| {
            let text = parent.display().to_string();
            if text.is_empty() {
                "/".to_string()
            } else {
                text
            }
        })
    }

    fn resolve(&self, path: &str) -> PathBuf {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return self.root.clone();
        }
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(candidate)
        }
    }
}

impl RemoteFs for LocalFs {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::LocalTerminal
    }

    fn root_path(&self) -> String {
        self.root.display().to_string()
    }

    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError> {
        let target = self.resolve(path);
        let read_dir = fs::read_dir(&target).map_err(|err| map_io_error(&target, err))?;
        let mut entries = Vec::new();
        for item in read_dir {
            let item = item.map_err(|err| map_io_error(&target, err))?;
            let entry_path = item.path();
            if let Ok(entry) = entry_from_path(&entry_path) {
                entries.push(entry);
            }
        }
        entries.sort_by(|a, b| {
            b.kind
                .is_container()
                .cmp(&a.kind.is_container())
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
        });
        Ok(entries)
    }

    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError> {
        let target = self.resolve(path);
        entry_from_path(&target)
    }

    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError> {
        let target = self.resolve(path);
        let file = fs::File::open(&target).map_err(|err| map_io_error(&target, err))?;
        let mut buf = Vec::new();
        file.take(max_bytes as u64)
            .read_to_end(&mut buf)
            .map_err(|err| map_io_error(&target, err))?;
        Ok(buf)
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        fs::write(&target, data).map_err(|err| map_io_error(&target, err))
    }

    fn mkdir(&self, path: &str) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        fs::create_dir_all(&target).map_err(|err| map_io_error(&target, err))
    }

    fn remove(&self, path: &str) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        let meta = fs::symlink_metadata(&target).map_err(|err| map_io_error(&target, err))?;
        if meta.is_dir() {
            fs::remove_dir_all(&target).map_err(|err| map_io_error(&target, err))
        } else {
            fs::remove_file(&target).map_err(|err| map_io_error(&target, err))
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
        let src = self.resolve(from);
        let dst = self.resolve(to);
        fs::rename(&src, &dst).map_err(|err| map_io_error(&src, err))
    }
}

fn entry_from_path(path: &Path) -> Result<FileEntry, ProtocolError> {
    let sym_meta = fs::symlink_metadata(path).map_err(|err| map_io_error(path, err))?;
    let file_type = sym_meta.file_type();
    let (kind, size, modified, readonly) = if file_type.is_symlink() {
        let target_meta = fs::metadata(path).ok();
        let kind = if target_meta.as_ref().is_some_and(|m| m.is_dir()) {
            FileKind::Directory
        } else {
            FileKind::Symlink
        };
        let meta = target_meta.as_ref().unwrap_or(&sym_meta);
        (
            kind,
            meta.len(),
            modified_epoch_secs(meta),
            meta.permissions().readonly(),
        )
    } else if file_type.is_dir() {
        (
            FileKind::Directory,
            0,
            modified_epoch_secs(&sym_meta),
            sym_meta.permissions().readonly(),
        )
    } else {
        (
            FileKind::File,
            sym_meta.len(),
            modified_epoch_secs(&sym_meta),
            sym_meta.permissions().readonly(),
        )
    };

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    Ok(FileEntry {
        name,
        path: path.display().to_string(),
        kind,
        size,
        modified_epoch_secs: modified,
        readonly,
    })
}

fn modified_epoch_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn map_io_error(path: &Path, err: std::io::Error) -> ProtocolError {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            ProtocolError::NotFound(format!("{}: {err}", path.display()))
        }
        std::io::ErrorKind::PermissionDenied => {
            ProtocolError::PermissionDenied(format!("{}: {err}", path.display()))
        }
        _ => ProtocolError::Io(format!("{}: {err}", path.display())),
    }
}
