use std::io;
use std::path::Path;

#[cfg(unix)]
use crate::os::unix;
#[cfg(windows)]
use crate::os::windows;
use crate::units::ByteSize;

/// Total and available space in a disk.
#[derive(Debug, Clone, Copy)]
pub struct Disk {
    /// The total size of the disk.
    pub total: ByteSize,
    /// The amount of free space that the current user can use (e.g., excluding reserved ext4 root
    /// blocks).
    pub available: ByteSize,
}

impl Disk {
    /// Get information on the disk behind this path.
    pub fn of_path(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            unix::disk::of_path(path)
        }

        #[cfg(windows)]
        {
            windows::disk::of_path(path)
        }
    }
}
