//! Shared filesystem checks and publication for native Kimi sessions.

use std::fs;
use std::io::{self, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::session::{STATE_FILE, TRANSCRIPT_FILE};
use crate::path::PathBufExt as _;

pub(super) fn require(ok: bool, reason: &'static str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, reason))
    }
}

pub(super) fn regular(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    require(meta.is_file(), "expected a regular Kimi file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        require(meta.nlink() == 1, "linked Kimi files are unsafe")?;
    }
    Ok(())
}

pub(super) fn file(path: &Path) -> io::Result<String> {
    regular(path)?;
    let input = crate::fs::private::open_options().read(true).open(path)?;
    verify(&input, path)?;
    io::read_to_string(input)
}

pub(super) fn absent(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

pub(super) fn find_dir(sessions: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    require(sessions.symlink_metadata()?.is_dir(), "invalid Kimi sessions directory")?;
    let mut found = None;
    for entry in fs::read_dir(sessions)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        require(!kind.is_symlink(), "linked Kimi workspace")?;
        if !kind.is_dir() {
            continue;
        }
        let dir = entry.path().joined(id);
        if !absent(&dir)? {
            require(
                found.is_none() && dir.symlink_metadata()?.is_dir(),
                "ambiguous or linked Kimi session",
            )?;
            found = Some(dir);
        }
    }
    Ok(found)
}

pub(super) fn open_index(index: &Path) -> io::Result<fs::File> {
    let mut options = crate::fs::private::open_options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let out = options.read(true).append(true).open(index)?;
    out.try_lock().map_err(io::Error::other)?;
    verify(&out, index)?;
    Ok(out)
}

/// Reads the locked index again. Windows locks are mandatory, so there only the locked handle can
/// read it.
pub(super) fn reread(out: &mut fs::File, index: &Path) -> io::Result<String> {
    if cfg!(windows) {
        out.rewind()?;
        io::read_to_string(out)
    } else {
        file(index)
    }
}

fn verify(out: &fs::File, index: &Path) -> io::Result<()> {
    regular(index)?;
    let opened = out.metadata()?;
    require(opened.is_file(), "invalid Kimi file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let current = index.symlink_metadata()?;
        require(
            opened.nlink() == 1 && opened.dev() == current.dev() && opened.ino() == current.ino(),
            "Kimi file changed during open",
        )?;
    }
    Ok(())
}

pub(super) fn stage(bucket: &Path, meta: &Value, wire: &[u8]) -> io::Result<tempfile::TempDir> {
    let mut temp = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = temp.tempdir_in(bucket)?;
    let main = stage.path().join("agents/main");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&main)?;
    for (path, bytes) in [
        (stage.path().join(STATE_FILE), meta.to_string().as_bytes()),
        (main.joined(TRANSCRIPT_FILE), wire),
    ] {
        crate::fs::private::open_options()
            .create_new(true)
            .write(true)
            .open(path)?
            .write_all(bytes)?;
    }
    Ok(stage)
}

pub(super) fn publish(
    stage: &tempfile::TempDir,
    dest: &Path,
    out: &mut fs::File,
    index: &Path,
    before: &str,
    row: &Value,
) -> io::Result<()> {
    verify(out, index)?;
    require(reread(out, index)? == before, "the Kimi index changed during publication")?;
    require(absent(dest)?, "Kimi session already exists")?;
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        stage.path(),
        rustix::fs::CWD,
        dest,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    fs::rename(stage.path(), dest)?;
    let entry = format!("{row}\n");
    match out.write(entry.as_bytes()) {
        Ok(n) if n == entry.len() => {}
        result => {
            fs::remove_dir_all(dest)?;
            let written = result?;
            // Undo a short append only if no other writer has changed the index.
            let bytes = fs::read(index)?;
            if bytes.strip_prefix(before.as_bytes()) == Some(&entry.as_bytes()[..written]) {
                out.set_len(before.len() as u64)?;
            }
            return Err(io::Error::other("incomplete Kimi session index write"));
        }
    }
    Ok(())
}
