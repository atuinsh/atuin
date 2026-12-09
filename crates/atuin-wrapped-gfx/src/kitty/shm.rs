//! Shared memory frames (`t=s`): created, sized, mapped and filled (05-kitty.md §5.3).
#![allow(unsafe_code, reason = "macOS refuses write(2) on shared memory, so frames are mapped")]

use std::ffi::c_void;
use std::io;
use std::os::fd::AsFd;

use rustix::fs::Mode;
use rustix::mm::{MapFlags, ProtFlags};
use rustix::shm::OFlags;

use super::MediaName;

/// The longest name macOS accepts, leading `/` included.
const MAX_NAME_BYTES: usize = 30;

#[derive(Debug, thiserror::Error)]
pub enum ShmError {
    #[error("shared memory name {0:?} is longer than 30 bytes")]
    Name(String),
    #[error("failed to create shared memory {name:?}: {source}")]
    Open {
        name: String,
        #[source]
        source: io::Error,
    },
    /// `ftruncate` or `fallocate` failed, for example with `ENOSPC`.
    #[error("failed to size shared memory to {len} bytes: {source}")]
    Resize {
        len: usize,
        #[source]
        source: io::Error,
    },
    #[error("failed to map {len} bytes of shared memory: {source}")]
    Map {
        len: usize,
        #[source]
        source: io::Error,
    },
}

impl ShmError {
    /// Whether the name was taken (`EEXIST`), so another name may work.
    #[must_use]
    pub fn name_taken(&self) -> bool {
        matches!(self, Self::Open { source, .. } if source.kind() == io::ErrorKind::AlreadyExists)
    }
}

/// Creates shared memory object `name` holding `bytes` (05-kitty.md §5.3 steps 1-6).
///
/// # Errors
/// [`ShmError`]; `EEXIST` is `ShmError::Open` with that kind.
pub fn create(name: &str, bytes: &[u8]) -> Result<MediaName, ShmError> {
    if name.len() > MAX_NAME_BYTES {
        return Err(ShmError::Name(name.to_owned()));
    }
    let fd = rustix::shm::open(
        name,
        OFlags::CREATE | OFlags::EXCL | OFlags::RDWR,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|err| ShmError::Open {
        name: name.to_owned(),
        source: err.into(),
    })?;
    // From here on a failure drops `created`, which unlinks the object.
    let created = MediaName::SharedMemory(name.to_owned());
    fill(fd.as_fd(), bytes)?;
    Ok(created)
}

fn fill(fd: rustix::fd::BorrowedFd<'_>, bytes: &[u8]) -> Result<(), ShmError> {
    let len = bytes.len();
    let resize = |source: io::Error| ShmError::Resize { len, source };
    let size = u64::try_from(len).map_err(|_| resize(io::ErrorKind::FileTooLarge.into()))?;
    // Once only: a second ftruncate fails with EINVAL on macOS.
    rustix::fs::ftruncate(fd, size).map_err(|err| resize(err.into()))?;
    // /dev/shm is a tmpfs where ftruncate reserves nothing, so a full one would fault with SIGBUS
    // during the copy instead of failing here with ENOSPC.
    #[cfg(target_os = "linux")]
    rustix::fs::fallocate(fd, rustix::fs::FallocateFlags::empty(), 0, size)
        .map_err(|err| resize(err.into()))?;
    if bytes.is_empty() {
        return Ok(());
    }
    let mut mapping = Mapping::new(fd, len)?;
    mapping.bytes_mut().copy_from_slice(bytes);
    Ok(())
}

/// A shared read-write mapping of `len` bytes, unmapped on drop.
struct Mapping {
    ptr: *mut c_void,
    len: usize,
}

impl Mapping {
    fn new(fd: rustix::fd::BorrowedFd<'_>, len: usize) -> Result<Self, ShmError> {
        // SAFETY: a null address lets the kernel pick an unused range, so no live memory is
        // replaced, and `fd` was sized to at least `len` bytes.
        let ptr = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                fd,
                0,
            )
        }
        .map_err(|err| ShmError::Map {
            len,
            source: err.into(),
        })?;
        Ok(Self { ptr, len })
    }

    const fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` maps `len` readable and writable bytes until drop, and `&mut self` keeps
        // this the only slice into them.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` came from one `mmap`, and no slice into it outlives `&mut self`.
        let _ = unsafe { rustix::mm::munmap(self.ptr, self.len) };
    }
}
