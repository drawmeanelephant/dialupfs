use crate::config::Config;
use crate::fs::{sys, Attributes, NodeKind, Passthrough, SetAttributes, TimeSpec, ROOT_INO};
use crate::link::Link;
use crate::modem::Modem;
use fuser::{
    FileAttr, FileType, Filesystem, KernelConfig, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow,
};
use std::ffi::OsStr;
use std::io;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const TTL: Duration = Duration::from_secs(1);

pub struct DialupFs {
    pub core: Arc<Passthrough>,
    pub link: Arc<Link>,
    pub modem: Arc<Modem>,
    pub config: Arc<Config>,
}

impl DialupFs {
    pub fn new(
        core: Arc<Passthrough>,
        link: Arc<Link>,
        modem: Arc<Modem>,
        config: Arc<Config>,
    ) -> Self {
        Self {
            core,
            link,
            modem,
            config,
        }
    }

    fn begin(&self) {
        self.link.begin_operation();
    }

    fn begin_transfer(&self) -> io::Result<()> {
        self.begin();
        if self.modem.state() == crate::modem::ConnectionState::Connected {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(libc::ENOTCONN))
        }
    }

    fn attr(&self, attr: &Attributes) -> FileAttr {
        let kind = match attr.kind {
            NodeKind::File => FileType::RegularFile,
            NodeKind::Directory => FileType::Directory,
            NodeKind::Symlink => FileType::Symlink,
            NodeKind::Other => file_type_from_mode(attr.stat.mode),
        };
        let crtime = attr.stat.crtime.unwrap_or(std::time::UNIX_EPOCH);
        FileAttr {
            ino: attr.ino,
            size: attr.stat.size,
            blocks: attr.stat.blocks,
            atime: attr.stat.atime,
            mtime: attr.stat.mtime,
            ctime: attr.stat.ctime,
            crtime,
            kind,
            perm: attr.perm(),
            nlink: attr.stat.nlink as u32,
            uid: attr.stat.uid,
            gid: attr.stat.gid,
            rdev: attr.stat.rdev as u32,
            blksize: attr.stat.blksize as u32,
            flags: attr.stat.flags,
        }
    }

    fn error(reply: impl ErrorReply, error: io::Error) {
        reply.error(crate::fs::raw_errno(&error));
    }
}

trait ErrorReply {
    fn error(self, code: i32);
}

impl ErrorReply for ReplyEmpty {
    fn error(self, code: i32) {
        ReplyEmpty::error(self, code);
    }
}
impl ErrorReply for ReplyEntry {
    fn error(self, code: i32) {
        ReplyEntry::error(self, code);
    }
}
impl ErrorReply for ReplyAttr {
    fn error(self, code: i32) {
        ReplyAttr::error(self, code);
    }
}
impl ErrorReply for ReplyData {
    fn error(self, code: i32) {
        ReplyData::error(self, code);
    }
}
impl ErrorReply for ReplyOpen {
    fn error(self, code: i32) {
        ReplyOpen::error(self, code);
    }
}
impl ErrorReply for ReplyWrite {
    fn error(self, code: i32) {
        ReplyWrite::error(self, code);
    }
}
impl ErrorReply for ReplyCreate {
    fn error(self, code: i32) {
        ReplyCreate::error(self, code);
    }
}
impl ErrorReply for ReplyStatfs {
    fn error(self, code: i32) {
        ReplyStatfs::error(self, code);
    }
}
impl ErrorReply for fuser::ReplyDirectory {
    fn error(self, code: i32) {
        fuser::ReplyDirectory::error(self, code);
    }
}

fn file_type_from_mode(mode: u32) -> FileType {
    match mode & sys::mode_t_to_u32(libc::S_IFMT) {
        x if x == sys::mode_t_to_u32(libc::S_IFREG) => FileType::RegularFile,
        x if x == sys::mode_t_to_u32(libc::S_IFDIR) => FileType::Directory,
        x if x == sys::mode_t_to_u32(libc::S_IFLNK) => FileType::Symlink,
        x if x == sys::mode_t_to_u32(libc::S_IFIFO) => FileType::NamedPipe,
        x if x == sys::mode_t_to_u32(libc::S_IFCHR) => FileType::CharDevice,
        x if x == sys::mode_t_to_u32(libc::S_IFBLK) => FileType::BlockDevice,
        x if x == sys::mode_t_to_u32(libc::S_IFSOCK) => FileType::Socket,
        _ => FileType::RegularFile,
    }
}

fn time_or_now(value: Option<TimeOrNow>) -> Option<TimeSpec> {
    value.map(|time| match time {
        TimeOrNow::Now => TimeSpec::Now,
        TimeOrNow::SpecificTime(time) => TimeSpec::Time(time),
    })
}

impl Filesystem for DialupFs {
    fn init(&mut self, _req: &Request<'_>, config: &mut KernelConfig) -> Result<(), libc::c_int> {
        let _ = config.set_max_background(16);
        if self.config.strict {
            let _ = config.set_max_readahead(1);
        }
        Ok(())
    }

    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        self.begin();
        match self.core.lookup(parent, name) {
            Ok(attr) => {
                self.link.download(0);
                reply.entry(&TTL, &self.attr(&attr), 0);
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn forget(&mut self, _req: &Request<'_>, ino: u64, nlookup: u64) {
        self.core.forget(ino, nlookup);
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        self.begin();
        match self.core.getattr(ino) {
            Ok(attr) => reply.attr(&TTL, &self.attr(&attr)),
            Err(error) => Self::error(reply, error),
        }
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        self.begin();
        let attrs = SetAttributes {
            mode,
            uid,
            gid,
            size,
            atime: time_or_now(atime),
            mtime: time_or_now(mtime),
            flags,
        };
        match self.core.setattr(ino, attrs) {
            Ok(attr) => reply.attr(&TTL, &self.attr(&attr)),
            Err(error) => Self::error(reply, error),
        }
    }

    fn readlink(&mut self, _req: &Request<'_>, ino: u64, reply: ReplyData) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        match self.core.readlink(ino) {
            Ok(target) => {
                self.link.download(target.len() as u64);
                reply.data(&target);
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn mknod(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        reply: ReplyEntry,
    ) {
        self.begin();
        match self.core.mknod(parent, name, mode & !umask, rdev as u64) {
            Ok(attr) => reply.entry(&TTL, &self.attr(&attr), 0),
            Err(error) => Self::error(reply, error),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        reply: ReplyEntry,
    ) {
        self.begin();
        match self.core.mkdir(parent, name, mode & !umask) {
            Ok(attr) => reply.entry(&TTL, &self.attr(&attr), 0),
            Err(error) => Self::error(reply, error),
        }
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        self.begin();
        match self.core.unlink(parent, name) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        self.begin();
        match self.core.rmdir(parent, name) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn symlink(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        link_name: &OsStr,
        target: &std::path::Path,
        reply: ReplyEntry,
    ) {
        self.begin();
        match self.core.symlink(parent, link_name, target.as_os_str()) {
            Ok(attr) => reply.entry(&TTL, &self.attr(&attr), 0),
            Err(error) => Self::error(reply, error),
        }
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        self.begin();
        let no_replace = flags & 1 != 0;
        let exchange = flags & 2 != 0;
        match self
            .core
            .rename(parent, name, newparent, newname, no_replace, exchange)
        {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn link(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        newparent: u64,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        self.begin();
        match self.core.link(ino, newparent, newname) {
            Ok(attr) => reply.entry(&TTL, &self.attr(&attr), 0),
            Err(error) => Self::error(reply, error),
        }
    }

    fn open(&mut self, _req: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        match self.core.open(ino, flags) {
            Ok(fh) => {
                let open_flags = if self.config.strict {
                    fuser::consts::FOPEN_DIRECT_IO
                } else {
                    0
                };
                reply.opened(fh, open_flags);
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        if offset < 0 {
            Self::error(reply, io::Error::from_raw_os_error(libc::EINVAL));
            return;
        }
        match self.core.read(fh, offset as u64, size) {
            Ok(data) => {
                self.link.download(data.len() as u64);
                reply.data(&data);
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        if offset < 0 {
            Self::error(reply, io::Error::from_raw_os_error(libc::EINVAL));
            return;
        }
        match self.core.write(fh, offset as u64, data) {
            Ok(written) => {
                self.link.upload(written as u64);
                reply.written(written);
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn flush(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _lock_owner: u64,
        reply: ReplyEmpty,
    ) {
        self.begin();
        match self.core.flush(fh) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn release(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        match self.core.release(fh) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn fsync(&mut self, _req: &Request<'_>, _ino: u64, fh: u64, datasync: bool, reply: ReplyEmpty) {
        self.begin();
        match self.core.fsync(fh, datasync) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn opendir(&mut self, _req: &Request<'_>, ino: u64, _flags: i32, reply: ReplyOpen) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        match self.core.opendir(ino) {
            Ok(fh) => reply.opened(fh, 0),
            Err(error) => Self::error(reply, error),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        match self.core.readdir(fh, offset) {
            Ok(entries) => {
                let mut wire_bytes = 0u64;
                for entry in entries {
                    let kind = match entry.kind {
                        NodeKind::File => FileType::RegularFile,
                        NodeKind::Directory => FileType::Directory,
                        NodeKind::Symlink => FileType::Symlink,
                        NodeKind::Other => FileType::RegularFile,
                    };
                    wire_bytes += entry.name.len() as u64 + 32;
                    if reply.add(entry.ino, entry.offset, kind, entry.name) {
                        break;
                    }
                }
                self.link.download(wire_bytes);
                reply.ok();
            }
            Err(error) => Self::error(reply, error),
        }
    }

    fn releasedir(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _flags: i32,
        reply: ReplyEmpty,
    ) {
        match self.core.releasedir(fh) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn fsyncdir(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.begin();
        match self.core.fsyncdir(fh, datasync) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn statfs(&mut self, _req: &Request<'_>, _ino: u64, reply: ReplyStatfs) {
        self.begin();
        match self.core.statfs() {
            Ok(stat) => reply.statfs(
                stat.blocks,
                stat.bfree,
                stat.bavail,
                stat.files,
                stat.ffree,
                stat.bsize,
                stat.namelen,
                stat.frsize,
            ),
            Err(error) => Self::error(reply, error),
        }
    }

    fn access(&mut self, _req: &Request<'_>, ino: u64, mask: i32, reply: ReplyEmpty) {
        self.begin();
        match self.core.access(ino, mask) {
            Ok(()) => reply.ok(),
            Err(error) => Self::error(reply, error),
        }
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        if let Err(error) = self.begin_transfer() {
            Self::error(reply, error);
            return;
        }
        match self.core.create(parent, name, mode & !umask, flags) {
            Ok((attr, fh)) => {
                let open_flags = if self.config.strict {
                    fuser::consts::FOPEN_DIRECT_IO
                } else {
                    0
                };
                reply.created(&TTL, &self.attr(&attr), 0, fh, open_flags);
            }
            Err(error) => Self::error(reply, error),
        }
    }
}

pub fn mount_options(config: &Config) -> Vec<fuser::MountOption> {
    let mut options = vec![
        fuser::MountOption::FSName("dialupfs".to_string()),
        fuser::MountOption::Subtype("dialupfs".to_string()),
        fuser::MountOption::DefaultPermissions,
        fuser::MountOption::NoDev,
        fuser::MountOption::NoSuid,
    ];
    if config.read_only {
        options.push(fuser::MountOption::RO);
    }
    #[cfg(target_os = "macos")]
    {
        options.push(fuser::MountOption::CUSTOM("volname=dialupfs".to_string()));
        options.push(fuser::MountOption::CUSTOM("local".to_string()));
        if !config.strict {
            options.push(fuser::MountOption::CUSTOM("defer_permissions".to_string()));
        }
    }
    options
}

pub fn mount(config: Arc<Config>, modem: Arc<Modem>, link: Arc<Link>) -> io::Result<()> {
    let core = Passthrough::open_source(&config.source, config.read_only)?;
    let fs = DialupFs::new(core, link, modem, config.clone());
    fuser::mount2(fs, &config.mountpoint, &mount_options(&config))
}

pub fn spawn(
    config: Arc<Config>,
    modem: Arc<Modem>,
    link: Arc<Link>,
) -> io::Result<fuser::BackgroundSession> {
    let core = Passthrough::open_source(&config.source, config.read_only)?;
    let fs = DialupFs::new(core, link, modem, config.clone());
    fuser::spawn_mount2(fs, &config.mountpoint, &mount_options(&config))
}

pub const ROOT: u64 = ROOT_INO;
