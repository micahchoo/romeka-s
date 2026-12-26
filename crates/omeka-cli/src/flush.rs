//! Wait until what was written is on the disk, so that a power cut cannot take it back.

use std::fs::File;
use std::io;
use std::path::Path;

/// Put the file or the folder `path`, and all that was written in it, on the disk.
///
/// # Errors
/// When the path cannot be opened, or the disk reports a write that failed.
#[cfg(target_os = "linux")]
pub fn flush(path: &Path) -> io::Result<()> {
    // One call for the whole file system: a call for each file waits for the disk each time.
    Ok(rustix::fs::syncfs(File::open(path)?)?)
}

/// Put the file or the folder `path`, and all that was written in it, on the disk.
///
/// # Errors
/// When the path cannot be opened, or the disk reports a write that failed.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn flush(path: &Path) -> io::Result<()> {
    flush_tree(path)?;
    flush_name(path);
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn flush_tree(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        for entry in std::fs::read_dir(path)? {
            flush_tree(&entry?.path())?;
        }
    } else if !path.is_file() {
        return Ok(());
    }
    File::open(path)?.sync_all()
}

/// Does nothing: a folder cannot be opened as a file here.
///
/// # Errors
/// Never.
#[cfg(not(unix))]
pub fn flush(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Put the name of a file that was just renamed on the disk. Its bytes are not touched. A failure
/// is no error, because some network file systems refuse this for a folder.
pub fn flush_name(path: &Path) {
    let folder = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if let Ok(folder) = File::open(folder) {
        let _ = folder.sync_all();
    }
}
