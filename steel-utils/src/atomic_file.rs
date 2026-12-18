//! Crash-safe whole-file replacement.

use std::{io, path::Path};

use tokio::{fs, io::AsyncWriteExt};

/// Replaces `path` with `content` by syncing a uniquely named temporary file and renaming it.
///
/// Readers observe either the previous file or the complete new one, never a partial write.
/// Like [`std::fs::write`], the parent directory must already exist.
pub async fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    // A bare file name has an empty parent; it lives in the working directory.
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp_path = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&temp_path).await?;
    let result = async {
        file.write_all(content).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&temp_path, path).await?;
        if cfg!(unix) {
            fs::File::open(parent).await?.sync_all().await?;
        }
        Ok(())
    }
    .await;
    if result.is_err()
        && let Err(error) = fs::remove_file(&temp_path).await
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
