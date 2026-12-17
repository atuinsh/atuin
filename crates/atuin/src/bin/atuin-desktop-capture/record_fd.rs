//! The descriptor that Atuin names in [`APPS_RECORD_FD_VARIABLE`] for `apps` to write records to.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::{BorrowedFd, FromRawFd as _, OwnedFd, RawFd};

use atuin_desktop_capture::link::process::APPS_RECORD_FD_VARIABLE;
use eyre::{WrapErr as _, bail, eyre};
use rustix::fs::{FileType, OFlags};
use rustix::io::{Errno, FdFlags};

/// Parses the descriptor that `raw` names, and checks that the descriptor is an open writable
/// pipe or regular file other than a standard stream. The check leaves `FD_CLOEXEC` unchanged.
pub fn inspect(raw: &OsStr) -> eyre::Result<RawFd> {
    let fd: RawFd = raw.to_str().and_then(|value| value.parse().ok()).ok_or_else(|| {
        eyre!("{APPS_RECORD_FD_VARIABLE} must name a file descriptor, but it is {raw:?}")
    })?;
    check(fd).wrap_err_with(|| format!("{APPS_RECORD_FD_VARIABLE} cannot use descriptor {fd}"))?;
    Ok(fd)
}

/// Checks `fd` again, sets `FD_CLOEXEC` on it, and takes ownership of it.
///
/// # Safety
///
/// The caller must guarantee that `fd` is exclusively owned by this process as an inherited
/// record descriptor, and that no other handle owns or closes it.
pub unsafe fn claim(fd: RawFd) -> eyre::Result<File> {
    let claim = || -> eyre::Result<OwnedFd> {
        check(fd)?;
        // SAFETY: The caller guarantees that this process owns `fd` exclusively, and `check`
        // verified that `fd` is open and isn't a standard stream.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let flags = rustix::io::fcntl_getfd(&owned)?;
        rustix::io::fcntl_setfd(&owned, flags | FdFlags::CLOEXEC)?;
        Ok(owned)
    };
    claim()
        .map(File::from)
        .wrap_err_with(|| format!("{APPS_RECORD_FD_VARIABLE} cannot claim descriptor {fd}"))
}

/// Checks that `fd` is an open writable pipe or regular file other than a standard stream.
fn check(fd: RawFd) -> eyre::Result<()> {
    if fd <= 2 {
        bail!("file descriptor {fd} must be greater than 2");
    }
    // SAFETY: `fd` isn't -1, and the borrow lasts only for the queries below, which don't change
    // the descriptor. A closed `fd` fails the first query with `EBADF`.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let status = rustix::fs::fcntl_getfl(borrowed).map_err(|errno| match errno {
        Errno::BADF => eyre!("file descriptor {fd} is not open"),
        errno => eyre!(io::Error::from(errno)).wrap_err("could not query the descriptor"),
    })?;
    let access = status & OFlags::ACCMODE;
    if access != OFlags::WRONLY && access != OFlags::RDWR {
        bail!("file descriptor {fd} is not open for writing");
    }
    let stat = rustix::fs::fstat(borrowed).wrap_err("could not query the descriptor")?;
    if !matches!(FileType::from_raw_mode(stat.st_mode), FileType::Fifo | FileType::RegularFile) {
        bail!("file descriptor {fd} is neither a pipe nor a regular file");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::os::fd::{AsFd as _, AsRawFd as _, IntoRawFd as _};
    use std::os::unix::net::UnixStream;

    use rstest::rstest;

    use super::*;

    fn raw(fd: RawFd) -> std::ffi::OsString {
        fd.to_string().into()
    }

    #[rstest]
    #[case::negative("-1")]
    #[case::stdin("0")]
    #[case::stdout("1")]
    #[case::stderr("2")]
    #[case::not_a_number("abc")]
    #[case::closed("999999")]
    fn invalid_closed_and_standard_descriptors_are_rejected(#[case] fd: &str) {
        assert!(inspect(OsStr::new(fd)).is_err());
    }

    #[rstest]
    fn read_only_descriptors_and_sockets_are_rejected() {
        let (reader, _writer) = io::pipe().unwrap();
        let err = inspect(&raw(reader.as_raw_fd())).unwrap_err();
        assert!(format!("{err:#}").contains("not open for writing"), "{err:#}");

        let file = File::open(tempfile::NamedTempFile::new().unwrap().path()).unwrap();
        assert!(inspect(&raw(file.as_raw_fd())).is_err());

        let (socket, _other) = UnixStream::pair().unwrap();
        let err = inspect(&raw(socket.as_raw_fd())).unwrap_err();
        assert!(format!("{err:#}").contains("neither a pipe nor a regular file"), "{err:#}");
    }

    enum Target {
        Pipe,
        File,
    }

    /// `inspect` keeps the descriptor inheritable, and `claim` marks it close-on-exec.
    #[rstest]
    fn claim_sets_cloexec_that_inspect_leaves_clear(
        #[values(Target::Pipe, Target::File)] target: Target,
    ) {
        let (mut reader, writer) = match target {
            Target::Pipe => {
                let (reader, writer) = io::pipe().unwrap();
                (Some(reader), OwnedFd::from(writer))
            }
            Target::File => (None, OwnedFd::from(tempfile::tempfile().unwrap())),
        };
        // `dup` leaves `FD_CLOEXEC` clear.
        let dup = rustix::io::dup(&writer).unwrap();
        drop(writer);
        let fd = dup.into_raw_fd();

        assert_eq!(inspect(&raw(fd)).unwrap(), fd);
        // SAFETY: `fd` came from `into_raw_fd` above and is still open.
        let flags = rustix::io::fcntl_getfd(unsafe { BorrowedFd::borrow_raw(fd) }).unwrap();
        assert!(!flags.contains(FdFlags::CLOEXEC));

        // SAFETY: Nothing else owns `fd`.
        let mut file = unsafe { claim(fd) }.unwrap();
        assert!(rustix::io::fcntl_getfd(file.as_fd()).unwrap().contains(FdFlags::CLOEXEC));

        file.write_all(b"ok").unwrap();
        drop(file);
        if let Some(reader) = &mut reader {
            let mut received = String::new();
            reader.read_to_string(&mut received).unwrap();
            assert_eq!(received, "ok");
        }
    }
}
