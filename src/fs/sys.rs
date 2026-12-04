use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::FromRawFd;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blksize: u64,
    pub blocks: u64,
    pub atime: std::time::SystemTime,
    pub mtime: std::time::SystemTime,
    pub ctime: std::time::SystemTime,
    pub crtime: Option<std::time::SystemTime>,
    pub flags: u32,
}

#[allow(clippy::useless_conversion)]
pub fn mode_t_to_u32(value: libc::mode_t) -> u32 {
    u32::from(value)
}

#[allow(clippy::useless_conversion)]
pub fn nlink_t_to_u64(value: libc::nlink_t) -> u64 {
    u64::from(value)
}

#[cfg(target_os = "macos")]
fn system_time(sec: libc::time_t, nsec: libc::c_long) -> std::time::SystemTime {
    if sec < 0 {
        std::time::SystemTime::UNIX_EPOCH
            .checked_sub(std::time::Duration::new((-sec) as u64, nsec.max(0) as u32))
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    } else {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(sec as u64, nsec.max(0) as u32)
    }
}

#[cfg(target_os = "macos")]
impl From<&libc::stat> for Stat {
    fn from(st: &libc::stat) -> Self {
        Stat {
            dev: st.st_dev as u64,
            ino: st.st_ino,
            mode: st.st_mode as u32,
            nlink: nlink_t_to_u64(st.st_nlink),
            uid: st.st_uid,
            gid: st.st_gid,
            rdev: st.st_rdev as u64,
            size: st.st_size.max(0) as u64,
            blksize: st.st_blksize.max(0) as u64,
            blocks: st.st_blocks.max(0) as u64,
            atime: system_time(st.st_atime, st.st_atime_nsec),
            mtime: system_time(st.st_mtime, st.st_mtime_nsec),
            ctime: system_time(st.st_ctime, st.st_ctime_nsec),
            crtime: Some(system_time(st.st_birthtime, st.st_birthtime_nsec)),
            flags: st.st_flags,
        }
    }
}

#[cfg(target_os = "linux")]
impl From<&libc::stat> for Stat {
    fn from(st: &libc::stat) -> Self {
        Stat {
            dev: st.st_dev,
            ino: st.st_ino,
            mode: st.st_mode,
            nlink: nlink_t_to_u64(st.st_nlink),
            uid: st.st_uid,
            gid: st.st_gid,
            rdev: st.st_rdev,
            size: st.st_size.max(0) as u64,
            blksize: st.st_blksize.max(0) as u64,
            blocks: st.st_blocks.max(0) as u64,
            atime: system_time(st.st_atime, st.st_atime_nsec),
            mtime: system_time(st.st_mtime, st.st_mtime_nsec),
            ctime: system_time(st.st_ctime, st.st_ctime_nsec),
            crtime: None,
            flags: 0,
        }
    }
}

#[cfg(target_os = "linux")]
fn system_time(sec: libc::time_t, nsec: libc::c_long) -> std::time::SystemTime {
    if sec < 0 {
        std::time::SystemTime::UNIX_EPOCH
            .checked_sub(std::time::Duration::new(
                (-sec) as u64,
                nsec.clamp(0, 999_999_999) as u32,
            ))
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    } else {
        std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::new(sec as u64, nsec.clamp(0, 999_999_999) as u32)
    }
}

pub fn cstring(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn check_ptr(result: *mut libc::c_void) -> io::Result<*mut libc::c_void> {
    if result.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

#[allow(dead_code)]
fn _uses_check_ptr(ptr: *mut libc::c_void) -> io::Result<*mut libc::c_void> {
    check_ptr(ptr)
}

pub fn open_dir_path(path: &Path) -> io::Result<File> {
    let path = cstring(path.as_os_str())?;
    open_dir_raw(libc::AT_FDCWD, &path)
}

pub fn open_dir_at(dirfd: i32, name: &CStr) -> io::Result<File> {
    open_dir_raw(dirfd, name)
}

pub fn open_dir_path_read(path: &Path) -> io::Result<File> {
    let path = cstring(path.as_os_str())?;
    open_dir_read_raw(libc::AT_FDCWD, &path)
}

pub fn open_dir_at_read(dirfd: i32, name: &CStr) -> io::Result<File> {
    open_dir_read_raw(dirfd, name)
}

fn open_dir_read_raw(dirfd: i32, name: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dirfd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(target_os = "macos")]
fn open_dir_raw(dirfd: i32, name: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dirfd,
            name.as_ptr(),
            libc::O_SEARCH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(target_os = "linux")]
fn open_dir_raw(dirfd: i32, name: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dirfd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub fn openat(dirfd: i32, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    let fd = unsafe { libc::openat(dirfd, name.as_ptr(), flags, mode as libc::c_uint) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub fn fstat(fd: i32) -> io::Result<Stat> {
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    check(unsafe { libc::fstat(fd, &mut stat) })?;
    Ok(Stat::from(&stat))
}

pub fn fstatat(dirfd: i32, name: &CStr, _follow: bool) -> io::Result<Stat> {
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    check(unsafe { libc::fstatat(dirfd, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(Stat::from(&stat))
}

pub fn fchmodat(dirfd: i32, name: &CStr, mode: u32, flags: i32) -> io::Result<()> {
    check(unsafe { libc::fchmodat(dirfd, name.as_ptr(), mode as libc::mode_t, flags) })
}

#[cfg(target_os = "macos")]
pub fn lchmod(name: &CStr, mode: u32, dirfd: i32) -> io::Result<()> {
    let path = format!("/dev/fd/{dirfd}/{}", name.to_string_lossy());
    let path = CString::new(path).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    check(unsafe { libc::lchmod(path.as_ptr(), mode as libc::mode_t) })
}

pub fn fchownat(
    dirfd: i32,
    name: &CStr,
    uid: Option<u32>,
    gid: Option<u32>,
    flags: i32,
) -> io::Result<()> {
    let uid = uid.map(|v| v as libc::uid_t).unwrap_or(u32::MAX);
    let gid = gid.map(|v| v as libc::gid_t).unwrap_or(u32::MAX);
    check(unsafe { libc::fchownat(dirfd, name.as_ptr(), uid, gid, flags) })
}

pub fn utimensat(
    dirfd: i32,
    name: &CStr,
    times: &[libc::timespec; 2],
    flags: i32,
) -> io::Result<()> {
    check(unsafe { libc::utimensat(dirfd, name.as_ptr(), times.as_ptr(), flags) })
}

pub fn readlinkat(dirfd: i32, name: &CStr) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; 4096];
    let read = unsafe {
        libc::readlinkat(
            dirfd,
            name.as_ptr(),
            buffer.as_mut_ptr() as *mut _,
            buffer.len(),
        )
    };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(read as usize);
    Ok(buffer)
}

pub fn mknodat(dirfd: i32, name: &CStr, mode: u32, rdev: u64) -> io::Result<()> {
    check(unsafe {
        libc::mknodat(
            dirfd,
            name.as_ptr(),
            mode as libc::mode_t,
            rdev as libc::dev_t,
        )
    })
}

pub fn mkdirat(dirfd: i32, name: &CStr, mode: u32) -> io::Result<()> {
    check(unsafe { libc::mkdirat(dirfd, name.as_ptr(), mode as libc::mode_t) })
}

pub fn unlinkat(dirfd: i32, name: &CStr, flags: i32) -> io::Result<()> {
    check(unsafe { libc::unlinkat(dirfd, name.as_ptr(), flags) })
}

pub fn symlinkat(target: &CStr, dirfd: i32, name: &CStr) -> io::Result<()> {
    check(unsafe { libc::symlinkat(target.as_ptr(), dirfd, name.as_ptr()) })
}

pub fn linkat(
    oldfd: i32,
    oldname: &CStr,
    newfd: i32,
    newname: &CStr,
    flags: i32,
) -> io::Result<()> {
    check(unsafe { libc::linkat(oldfd, oldname.as_ptr(), newfd, newname.as_ptr(), flags) })
}

pub fn faccessat(dirfd: i32, name: &CStr, mode: i32, flags: i32) -> io::Result<()> {
    check(unsafe { libc::faccessat(dirfd, name.as_ptr(), mode, flags) })
}

#[cfg(target_os = "linux")]
pub fn renameat(
    oldfd: i32,
    oldname: &CStr,
    newfd: i32,
    newname: &CStr,
    no_replace: bool,
    exchange: bool,
) -> io::Result<()> {
    if exchange || no_replace {
        let flags = if exchange {
            libc::RENAME_EXCHANGE
        } else {
            libc::RENAME_NOREPLACE
        };
        check(unsafe { libc::renameat2(oldfd, oldname.as_ptr(), newfd, newname.as_ptr(), flags) })
    } else {
        check(unsafe { libc::renameat(oldfd, oldname.as_ptr(), newfd, newname.as_ptr()) })
    }
}

#[cfg(target_os = "macos")]
pub fn renameat(
    oldfd: i32,
    oldname: &CStr,
    newfd: i32,
    newname: &CStr,
    no_replace: bool,
    exchange: bool,
) -> io::Result<()> {
    if exchange || no_replace {
        let flags = if exchange {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        check(unsafe {
            libc::renameatx_np(oldfd, oldname.as_ptr(), newfd, newname.as_ptr(), flags)
        })
    } else {
        check(unsafe { libc::renameat(oldfd, oldname.as_ptr(), newfd, newname.as_ptr()) })
    }
}

pub fn pread(fd: i32, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    loop {
        let result = unsafe {
            libc::pread(
                fd,
                buffer.as_mut_ptr() as *mut libc::c_void,
                buffer.len(),
                offset as libc::off_t,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Ok(result as usize);
    }
}

pub fn pwrite(fd: i32, data: &[u8], offset: u64) -> io::Result<usize> {
    let mut written = 0;
    while written < data.len() {
        let result = unsafe {
            libc::pwrite(
                fd,
                data[written..].as_ptr() as *const libc::c_void,
                data.len() - written,
                (offset + written as u64) as libc::off_t,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short write"));
        }
        written += result as usize;
    }
    Ok(written)
}

pub fn ftruncate(fd: i32, size: u64) -> io::Result<()> {
    check(unsafe { libc::ftruncate(fd, size as libc::off_t) })
}

pub fn fsync(fd: i32, datasync: bool) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if !datasync {
            let result = unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) };
            if result == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
        }
    }
    let _ = datasync;
    check(unsafe { libc::fsync(fd) })
}

pub fn chflagsat(dirfd: i32, name: &CStr, flags: u32) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let path = format!("/dev/fd/{dirfd}/{}", name.to_string_lossy());
        let path = CString::new(path).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        check(unsafe { libc::lchflags(path.as_ptr(), flags) })?;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (dirfd, name, flags);
    }
    Ok(())
}

pub use crate::fs::Statfs;

#[cfg(target_os = "macos")]
pub fn fstatfs(fd: i32) -> io::Result<Statfs> {
    let mut stat = unsafe { std::mem::zeroed::<libc::statfs>() };
    check(unsafe { libc::fstatfs(fd, &mut stat) })?;
    Ok(Statfs {
        blocks: stat.f_blocks,
        bfree: stat.f_bfree,
        bavail: stat.f_bavail,
        files: stat.f_files,
        ffree: stat.f_ffree,
        bsize: stat.f_bsize,
        namelen: 255,
        frsize: stat.f_bsize,
    })
}

#[cfg(target_os = "linux")]
pub fn fstatfs(fd: i32) -> io::Result<Statfs> {
    let mut stat = unsafe { std::mem::zeroed::<libc::statfs>() };
    check(unsafe { libc::fstatfs(fd, &mut stat) })?;
    Ok(Statfs {
        blocks: stat.f_blocks as u64,
        bfree: stat.f_bfree as u64,
        bavail: stat.f_bavail as u64,
        files: stat.f_files as u64,
        ffree: stat.f_ffree as u64,
        bsize: stat.f_bsize as u32,
        namelen: stat.f_namelen as u32,
        frsize: if stat.f_frsize > 0 {
            stat.f_frsize as u32
        } else {
            stat.f_bsize as u32
        },
    })
}

#[derive(Debug)]
pub struct RawDirEntry {
    pub raw_name: CString,
    pub kind: crate::fs::NodeKind,
}

pub fn read_dir(fd: i32) -> io::Result<Vec<RawDirEntry>> {
    let dir = unsafe { libc::fdopendir(libc::dup(fd)) };
    if dir.is_null() {
        return Err(io::Error::last_os_error());
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            unsafe { libc::closedir(self.0) };
        }
    }
    let guard = DirGuard(dir);
    let mut entries = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(guard.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error().is_some_and(|code| code != 0) {
                let errno = error.raw_os_error().unwrap();
                if errno == libc::EINTR {
                    continue;
                }
            }
            break;
        }
        let entry = unsafe { &*entry };
        let name = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let kind = match entry.d_type {
            libc::DT_REG => crate::fs::NodeKind::File,
            libc::DT_DIR => crate::fs::NodeKind::Directory,
            libc::DT_LNK => crate::fs::NodeKind::Symlink,
            _ => crate::fs::NodeKind::Other,
        };
        entries.push(RawDirEntry {
            raw_name: name.to_owned(),
            kind,
        });
    }
    Ok(entries)
}

#[allow(dead_code)]
fn _assert_layout() {
    let _ = std::mem::size_of::<libc::stat>();
}
