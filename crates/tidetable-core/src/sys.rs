//! What the standard library does not offer: liveness, file identity, the guard's ownership.

use std::fs::File;
use std::io;
use std::path::Path;

pub use imp::*;

/// Whether the file at `path` is the one `file` has open.
pub fn same_file(file: &File, path: &Path) -> bool {
    match (identity(file), open_for_identity(path)) {
        (Ok(a), Ok(other)) => identity(&other).is_ok_and(|b| a == b),
        _ => false,
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER,
        ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE, STILL_ACTIVE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_FLAG_DELETE_ON_CLOSE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// Refused because someone else has the file open or is deleting it. Usually passes.
    pub fn is_sharing_refusal(e: &io::Error) -> bool {
        const CODES: [u32; 3] = [
            ERROR_ACCESS_DENIED,
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
        ];
        e.raw_os_error()
            .is_some_and(|c| CODES.contains(&(c as u32)))
    }

    /// Whether `pid` is running; None when we cannot tell, which never means dead.
    pub fn pid_alive(pid: i64) -> Option<bool> {
        let pid = u32::try_from(pid).ok().filter(|p| *p > 0)?;
        // SAFETY: plain calls; `code` outlives them and the handle is closed once.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                // INVALID_PARAMETER means no such pid; anything else (typically
                // ACCESS_DENIED) means it exists but is not ours to look at.
                return (GetLastError() == ERROR_INVALID_PARAMETER).then_some(false);
            }
            let mut code = 0;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            (ok != 0).then_some(code == STILL_ACTIVE as u32)
        }
    }

    /// The name Python's `socket.gethostname()` returns.
    pub fn hostname() -> String {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: `len` is the buffer's size in characters; on success, the length written.
        let ok = unsafe {
            GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut len)
        };
        if ok == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    /// Exclusive create. Not shared for deletion, so while we hold the lock Windows itself
    /// refuses to let anyone remove it, as with a lock Python holds.
    pub fn create_lock_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
    }

    pub fn open_for_identity(path: &Path) -> io::Result<File> {
        // No access rights asked for, so no share mode can refuse it.
        OpenOptions::new().access_mode(0).open(path)
    }

    pub fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
        // SAFETY: the struct is plain data and the handle is open for the call.
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ))
        }
    }

    /// Windows deletes the file when the handle closes, however it closes.
    pub struct Guard(#[allow(dead_code)] File);

    impl Guard {
        pub fn try_take(path: &Path) -> io::Result<Guard> {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(path)
                .map(Guard)
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    /// Only Windows refuses a rename or an unlink because a file is open.
    pub fn is_sharing_refusal(_: &io::Error) -> bool {
        false
    }

    /// Whether `pid` is running; None when we cannot tell, which never means dead.
    pub fn pid_alive(pid: i64) -> Option<bool> {
        // Zero and negatives address process groups.
        let pid = libc::pid_t::try_from(pid).ok().filter(|p| *p > 0)?;
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return Some(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Some(false),
            Some(libc::EPERM) => Some(true), // exists, owned by someone else
            _ => None,
        }
    }

    /// The name Python's `socket.gethostname()` returns.
    pub fn hostname() -> String {
        let mut buf = [0u8; 256];
        // SAFETY: the last byte is kept out of the call, so the name is always terminated.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
            return String::new();
        }
        let len = buf.iter().position(|b| *b == 0).unwrap_or(0);
        String::from_utf8_lossy(&buf[..len]).into_owned()
    }

    pub fn create_lock_file(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    pub fn open_for_identity(path: &Path) -> io::Result<File> {
        File::open(path)
    }

    pub fn identity(file: &File) -> io::Result<(u64, u64)> {
        file.metadata().map(|m| (m.dev(), m.ino()))
    }

    /// An flock, which the kernel drops with the process.
    pub struct Guard {
        path: PathBuf,
        _file: File,
    }

    impl Guard {
        pub fn try_take(path: &Path) -> io::Result<Guard> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            // SAFETY: the descriptor is open for the call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // The last owner unlinked the file while we opened it: our lock guards nothing.
            if !same_file(&file, path) {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(Guard {
                path: path.to_path_buf(),
                _file: file,
            })
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path); // before the close: we still hold the flock
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liveness_has_three_answers() {
        assert_eq!(pid_alive(std::process::id().into()), Some(true));
        assert_eq!(pid_alive(2_147_483_647), Some(false));
        for unknowable in [0, -1, i64::MAX] {
            assert_eq!(pid_alive(unknowable), None);
        }
    }

    #[test]
    fn a_probed_child_survives_and_is_dead_once_it_exits() {
        use std::process::{Command, Stdio};
        // A process that waits on stdin: `sort` exists on every platform we run on.
        let mut child = Command::new("sort")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().into();
        assert_eq!(pid_alive(pid), Some(true));
        assert!(child.try_wait().unwrap().is_none(), "the probe killed it");
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(pid_alive(pid), Some(false));
    }
}
