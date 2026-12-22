//! Native persistence: upstream-compatible JSONL v4 sessions, settings, credentials and workspaces.

pub mod credentials;
pub mod settings;
pub mod session;
pub mod workspace;

pub use credentials::CredentialsStore;
pub use settings::SettingsStore;
pub use session::{EventOptions, SessionHeader, SessionLog, SessionMeta, SessionStore};
pub use workspace::WorkspaceStore;

use std::path::Path;

/// Write bytes to a sibling temporary file, fsync, then rename over the destination.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}
