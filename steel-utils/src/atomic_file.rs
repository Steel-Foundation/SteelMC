//! Crash-safe whole-file replacement.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};

use tokio::task::spawn_blocking;

/// Synchronously replaces `path` with `content` by syncing a uniquely named temporary file
/// and renaming it.
///
/// Readers observe either the previous file or the complete new one, never a partial write.
/// Like [`std::fs::write`], the parent directory must already exist.
pub fn write_sync(path: &Path, content: &[u8]) -> io::Result<()> {
    // A bare file name has an empty parent; it lives in the working directory.
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp_path = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    let result = (|| -> io::Result<()> {
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        if cfg!(unix) {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err()
        && let Err(error) = fs::remove_file(&temp_path)
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            %error,
            path = %temp_path.display(),
            "Failed to remove an uncommitted temporary file"
        );
    }
    result
}

/// Replaces `path` with `content` by syncing a uniquely named temporary file and renaming it.
///
/// Readers observe either the previous file or the complete new one, never a partial write.
/// Like [`std::fs::write`], the parent directory must already exist.
pub async fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    let path = path.to_path_buf();
    let content = content.to_vec();
    spawn_blocking(move || write_sync(&path, &content))
        .await
        .map_err(|error| io::Error::other(format!("atomic file write task failed: {error}")))?
}
