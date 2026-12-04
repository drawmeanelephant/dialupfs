pub mod fuse;
pub mod sys;

use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

pub use sys::Stat;

pub const ROOT_INO: u64 = 1;
pub const GENERATION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    File,
    Directory,
    Symlink,
    Other,
}

impl NodeKind {
    pub fn from_mode(mode: u32) -> Self {
        match mode & sys::mode_t_to_u32(libc::S_IFMT) {
            x if x == sys::mode_t_to_u32(libc::S_IFREG) => NodeKind::File,
            x if x == sys::mode_t_to_u32(libc::S_IFDIR) => NodeKind::Directory,
            x if x == sys::mode_t_to_u32(libc::S_IFLNK) => NodeKind::Symlink,
            _ => NodeKind::Other,
        }
    }

    pub fn is_dir(self) -> bool {
        self == NodeKind::Directory
    }
}

#[derive(Debug, Clone)]
pub struct Attributes {
    pub ino: u64,
    pub stat: Stat,
    pub kind: NodeKind,
}

impl Attributes {
    pub fn size(&self) -> u64 {
        self.stat.size
    }

    pub fn perm(&self) -> u16 {
        (self.stat.mode & 0o7777) as u16
    }
}

#[derive(Debug, Clone)]
pub struct DirectoryEntry {
    pub ino: u64,
    pub name: OsString,
    pub kind: NodeKind,
    pub offset: i64,
}

#[derive(Debug, Clone, Default)]
pub struct SetAttributes {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub size: Option<u64>,
    pub atime: Option<TimeSpec>,
    pub mtime: Option<TimeSpec>,
    pub flags: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSpec {
    Now,
    Time(SystemTime),
    Omit,
}

impl TimeSpec {
    fn to_timespec(self) -> libc::timespec {
        match self {
            TimeSpec::Now => libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_NOW,
            },
            TimeSpec::Omit => libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            TimeSpec::Time(time) => {
                let duration = time
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or(Duration::ZERO);
                libc::timespec {
                    tv_sec: duration.as_secs() as libc::time_t,
                    tv_nsec: duration.subsec_nanos() as libc::c_long,
                }
            }
        }
    }
}

#[derive(Debug)]
struct Node {
    ino: u64,
    parent: u64,
    name: Option<CString>,
    kind: NodeKind,
    identity: Option<(u64, u64)>,
    dir: Option<Arc<File>>,
    file: Option<Arc<File>>,
}

impl Node {
    fn is_root(&self) -> bool {
        self.ino == ROOT_INO
    }
}

#[derive(Debug)]
enum HandleKind {
    File(Arc<File>),
    Directory(Vec<DirectoryEntry>),
}

#[derive(Debug)]
struct Handle {
    ino: u64,
    kind: HandleKind,
}

#[derive(Debug, Default)]
struct NodeTable {
    by_ino: HashMap<u64, Arc<Node>>,
    by_identity: HashMap<(u64, u64), u64>,
    lookup_counts: HashMap<u64, u64>,
}

#[derive(Debug)]
pub struct Passthrough {
    root: Arc<File>,
    pub source: PathBuf,
    pub read_only: bool,
    nodes: RwLock<NodeTable>,
    handles: RwLock<HashMap<u64, Arc<Handle>>>,
    next_ino: std::sync::atomic::AtomicU64,
    next_handle: std::sync::atomic::AtomicU64,
}

impl Passthrough {
    pub fn open_source(source: &Path, read_only: bool) -> io::Result<Arc<Self>> {
        let canonical = source.canonicalize()?;
        let metadata = std::fs::metadata(&canonical)?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("source {} is not a directory", canonical.display()),
            ));
        }
        if is_mountpoint(&canonical) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "source {} is itself a mount point; refusing recursive mounting",
                    canonical.display()
                ),
            ));
        }
        let root = Arc::new(sys::open_dir_path(&canonical)?);
        let stat = sys::fstat(root.as_raw_fd())?;
        let mut table = NodeTable::default();
        table.by_ino.insert(
            ROOT_INO,
            Arc::new(Node {
                ino: ROOT_INO,
                parent: ROOT_INO,
                name: None,
                kind: NodeKind::Directory,
                identity: Some((stat.dev, stat.ino)),
                dir: Some(root.clone()),
                file: None,
            }),
        );
        table.by_identity.insert((stat.dev, stat.ino), ROOT_INO);
        table.lookup_counts.insert(ROOT_INO, 1);
        Ok(Arc::new(Self {
            root,
            source: canonical,
            read_only,
            nodes: RwLock::new(table),
            handles: RwLock::new(HashMap::new()),
            next_ino: std::sync::atomic::AtomicU64::new(ROOT_INO + 1),
            next_handle: std::sync::atomic::AtomicU64::new(1),
        }))
    }

    pub fn node_count(&self) -> usize {
        self.nodes.read().unwrap().by_ino.len()
    }

    pub fn lookup(&self, parent: u64, name: &OsStr) -> io::Result<Attributes> {
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        let stat = sys::fstatat(parent_fd.as_raw_fd(), &name, false)?;
        let ino = self.intern(parent, name, &stat)?;
        self.note_lookup(ino);
        self.attributes(ino)
    }

    pub fn getattr(&self, ino: u64) -> io::Result<Attributes> {
        self.attributes(ino)
    }

    pub fn setattr(&self, ino: u64, attrs: SetAttributes) -> io::Result<Attributes> {
        self.ensure_writable()?;
        let node = self.node(ino)?;
        let path = self.parent_fd(&node).and_then(|parent_fd| {
            let name = node_name(&node)?;
            self.verify_path_identity(&node, parent_fd.as_raw_fd(), name)?;
            Ok((parent_fd, name.to_owned()))
        });
        let needs_path = attrs.mode.is_some()
            || attrs.uid.is_some()
            || attrs.gid.is_some()
            || attrs.atime.is_some()
            || attrs.mtime.is_some()
            || attrs.flags.is_some();
        if let Ok((parent_fd, name)) = &path {
            if let Some(mode) = attrs.mode {
                if node.kind == NodeKind::Symlink {
                    #[cfg(target_os = "macos")]
                    {
                        sys::lchmod(name, mode, parent_fd.as_raw_fd())?;
                    }
                    #[cfg(target_os = "linux")]
                    {
                        let _ = (parent_fd, mode);
                    }
                } else {
                    sys::fchmodat(parent_fd.as_raw_fd(), name, mode, 0)?;
                }
            }
            if attrs.uid.is_some() || attrs.gid.is_some() {
                sys::fchownat(
                    parent_fd.as_raw_fd(),
                    name,
                    attrs.uid,
                    attrs.gid,
                    libc::AT_SYMLINK_NOFOLLOW,
                )?;
            }
            if attrs.atime.is_some() || attrs.mtime.is_some() {
                let times = [
                    attrs.atime.unwrap_or(TimeSpec::Omit).to_timespec(),
                    attrs.mtime.unwrap_or(TimeSpec::Omit).to_timespec(),
                ];
                sys::utimensat(
                    parent_fd.as_raw_fd(),
                    name,
                    &times,
                    libc::AT_SYMLINK_NOFOLLOW,
                )?;
            }
            if let Some(flags) = attrs.flags {
                sys::chflagsat(parent_fd.as_raw_fd(), name, flags)?;
            }
        } else if needs_path {
            return Err(path.err().unwrap());
        }
        if let Some(size) = attrs.size {
            if node.kind == NodeKind::Symlink {
                return Err(errno(libc::EINVAL));
            }
            let file = match &node.file {
                Some(file) => file.try_clone()?,
                None => self.open_node(&node, libc::O_WRONLY | libc::O_NOFOLLOW)?,
            };
            sys::ftruncate(file.as_raw_fd(), size)?;
        }
        self.attributes(ino)
    }

    pub fn readlink(&self, ino: u64) -> io::Result<Vec<u8>> {
        let node = self.node(ino)?;
        if node.kind != NodeKind::Symlink {
            return Err(errno(libc::EINVAL));
        }
        let parent_fd = self.parent_fd(&node)?;
        let name = node_name(&node)?;
        self.verify_path_identity(&node, parent_fd.as_raw_fd(), name)?;
        sys::readlinkat(parent_fd.as_raw_fd(), name)
    }

    pub fn mknod(&self, parent: u64, name: &OsStr, mode: u32, rdev: u64) -> io::Result<Attributes> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        sys::mknodat(parent_fd.as_raw_fd(), &name, mode, rdev)?;
        self.lookup(parent, OsStr::from_bytes(name.as_bytes()))
    }

    pub fn mkdir(&self, parent: u64, name: &OsStr, mode: u32) -> io::Result<Attributes> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        sys::mkdirat(parent_fd.as_raw_fd(), &name, mode)?;
        self.lookup(parent, OsStr::from_bytes(name.as_bytes()))
    }

    pub fn unlink(&self, parent: u64, name: &OsStr) -> io::Result<()> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        let links_before_unlink = sys::fstatat(parent_fd.as_raw_fd(), &name, false)
            .map(|stat| stat.nlink)
            .unwrap_or(1);
        sys::unlinkat(parent_fd.as_raw_fd(), &name, 0)?;
        self.invalidate(parent, &name, links_before_unlink > 1);
        Ok(())
    }

    pub fn rmdir(&self, parent: u64, name: &OsStr) -> io::Result<()> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        sys::unlinkat(parent_fd.as_raw_fd(), &name, libc::AT_REMOVEDIR)?;
        self.invalidate(parent, &name, false);
        Ok(())
    }

    pub fn symlink(&self, parent: u64, name: &OsStr, target: &OsStr) -> io::Result<Attributes> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        let target = CString::new(target.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "target contains NUL"))?;
        sys::symlinkat(&target, parent_fd.as_raw_fd(), &name)?;
        self.lookup(parent, OsStr::from_bytes(name.as_bytes()))
    }

    pub fn rename(
        &self,
        parent: u64,
        name: &OsStr,
        new_parent: u64,
        new_name: &OsStr,
        no_replace: bool,
        exchange: bool,
    ) -> io::Result<()> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let new_name = validate_component(new_name)?;
        let old_parent = self.node(parent)?;
        let new_parent_node = self.node(new_parent)?;
        let old_fd = self.dir_fd(&old_parent)?;
        let new_fd = self.dir_fd(&new_parent_node)?;
        sys::renameat(
            old_fd.as_raw_fd(),
            &name,
            new_fd.as_raw_fd(),
            &new_name,
            no_replace,
            exchange,
        )?;
        if exchange {
            self.swap_locations(parent, &name, new_parent, &new_name);
        } else {
            self.relocate(parent, &name, new_parent, &new_name);
        }
        Ok(())
    }

    fn swap_locations(&self, parent: u64, name: &CStr, new_parent: u64, new_name: &CStr) {
        let mut nodes = self.nodes.write().unwrap();
        let source = nodes
            .by_ino
            .values()
            .find(|node| node.parent == parent && node.name.as_deref() == Some(name))
            .cloned();
        let destination = nodes
            .by_ino
            .values()
            .find(|node| node.parent == new_parent && node.name.as_deref() == Some(new_name))
            .cloned();
        if let Some(source) = source {
            nodes.by_ino.insert(
                source.ino,
                Arc::new(Node {
                    ino: source.ino,
                    parent: new_parent,
                    name: Some(new_name.to_owned()),
                    kind: source.kind,
                    identity: source.identity,
                    dir: source.dir.clone(),
                    file: source.file.clone(),
                }),
            );
        }
        if let Some(destination) = destination {
            nodes.by_ino.insert(
                destination.ino,
                Arc::new(Node {
                    ino: destination.ino,
                    parent,
                    name: Some(name.to_owned()),
                    kind: destination.kind,
                    identity: destination.identity,
                    dir: destination.dir.clone(),
                    file: destination.file.clone(),
                }),
            );
        }
    }

    fn relocate(&self, parent: u64, name: &CStr, new_parent: u64, new_name: &CStr) {
        let mut nodes = self.nodes.write().unwrap();
        let source = nodes
            .by_ino
            .values()
            .find(|node| node.parent == parent && node.name.as_deref() == Some(name))
            .cloned();
        let destination = nodes
            .by_ino
            .values()
            .find(|node| node.parent == new_parent && node.name.as_deref() == Some(new_name))
            .cloned();
        if let Some(destination) = destination {
            if source.as_ref().map(|node| node.ino) != Some(destination.ino) {
                nodes.by_ino.remove(&destination.ino);
                if let Some(identity) = destination.identity {
                    nodes.by_identity.remove(&identity);
                }
                nodes.lookup_counts.remove(&destination.ino);
            }
        }
        if let Some(source) = source {
            let moved = Arc::new(Node {
                ino: source.ino,
                parent: new_parent,
                name: Some(new_name.to_owned()),
                kind: source.kind,
                identity: source.identity,
                dir: source.dir.clone(),
                file: source.file.clone(),
            });
            nodes.by_ino.insert(source.ino, moved);
        }
    }

    pub fn link(&self, ino: u64, new_parent: u64, new_name: &OsStr) -> io::Result<Attributes> {
        self.ensure_writable()?;
        let node = self.node(ino)?;
        let new_name = validate_component(new_name)?;
        let old_parent = self.node(node.parent)?;
        let new_parent_node = self.node(new_parent)?;
        let old_fd = self.dir_fd(&old_parent)?;
        let new_fd = self.dir_fd(&new_parent_node)?;
        sys::linkat(
            old_fd.as_raw_fd(),
            node_name(&node)?,
            new_fd.as_raw_fd(),
            &new_name,
            0,
        )?;
        self.lookup(new_parent, OsStr::from_bytes(new_name.as_bytes()))
    }

    pub fn open(&self, ino: u64, flags: i32) -> io::Result<u64> {
        if self.read_only && (flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_TRUNC)) != 0 {
            return Err(errno(libc::EROFS));
        }
        let node = self.node(ino)?;
        let file = if node.kind == NodeKind::Directory {
            self.dir_fd(&node)?
        } else {
            let file = Arc::new(self.open_node(&node, flags)?);
            self.attach_file(ino, file.clone());
            file
        };
        self.insert_handle(ino, HandleKind::File(file))
    }

    pub fn create(
        &self,
        parent: u64,
        name: &OsStr,
        mode: u32,
        flags: i32,
    ) -> io::Result<(Attributes, u64)> {
        self.ensure_writable()?;
        let name = validate_component(name)?;
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        let file = sys::openat(
            parent_fd.as_raw_fd(),
            &name,
            flags | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )?;
        let attrs = self.lookup(parent, OsStr::from_bytes(name.as_bytes()))?;
        let file = Arc::new(file);
        self.attach_file(attrs.ino, file.clone());
        let fh = self.insert_handle(attrs.ino, HandleKind::File(file))?;
        Ok((attrs, fh))
    }

    pub fn read(&self, fh: u64, offset: u64, size: u32) -> io::Result<Vec<u8>> {
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::File(file) => {
                let mut buffer = vec![0u8; size as usize];
                let read = sys::pread(file.as_raw_fd(), &mut buffer, offset)?;
                buffer.truncate(read);
                Ok(buffer)
            }
            HandleKind::Directory(_) => Err(errno(libc::EISDIR)),
        }
    }

    pub fn write(&self, fh: u64, offset: u64, data: &[u8]) -> io::Result<u32> {
        self.ensure_writable()?;
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::File(file) => {
                let written = sys::pwrite(file.as_raw_fd(), data, offset)?;
                Ok(written as u32)
            }
            HandleKind::Directory(_) => Err(errno(libc::EISDIR)),
        }
    }

    pub fn flush(&self, fh: u64) -> io::Result<()> {
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::File(_) => Ok(()),
            HandleKind::Directory(_) => Err(errno(libc::EBADF)),
        }
    }

    pub fn release(&self, fh: u64) -> io::Result<()> {
        self.handles.write().unwrap().remove(&fh);
        Ok(())
    }

    pub fn fsync(&self, fh: u64, datasync: bool) -> io::Result<()> {
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::File(file) => sys::fsync(file.as_raw_fd(), datasync),
            HandleKind::Directory(_) => Err(errno(libc::EINVAL)),
        }
    }

    pub fn opendir(&self, ino: u64) -> io::Result<u64> {
        let node = self.node(ino)?;
        if node.kind != NodeKind::Directory {
            return Err(errno(libc::ENOTDIR));
        }
        let dir = if node.is_root() {
            sys::open_dir_path_read(&self.source)?
        } else {
            let parent = self.node(node.parent)?;
            let parent_fd = self.dir_fd(&parent)?;
            sys::open_dir_at_read(parent_fd.as_raw_fd(), node_name(&node)?)?
        };
        let entries = self.snapshot_directory(ino, dir.as_raw_fd())?;
        self.insert_handle(ino, HandleKind::Directory(entries))
    }

    pub fn readdir(&self, fh: u64, offset: i64) -> io::Result<Vec<DirectoryEntry>> {
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::Directory(entries) => Ok(entries
                .iter()
                .filter(|entry| entry.offset > offset)
                .cloned()
                .collect()),
            HandleKind::File(_) => Err(errno(libc::ENOTDIR)),
        }
    }

    pub fn releasedir(&self, fh: u64) -> io::Result<()> {
        self.release(fh)
    }

    pub fn fsyncdir(&self, fh: u64, datasync: bool) -> io::Result<()> {
        let handle = self.handle(fh)?;
        match &handle.kind {
            HandleKind::Directory(_) => {
                let node = self.node(handle.ino)?;
                let dir = self.dir_fd(&node)?;
                sys::fsync(dir.as_raw_fd(), datasync)
            }
            HandleKind::File(_) => Err(errno(libc::ENOTDIR)),
        }
    }

    pub fn statfs(&self) -> io::Result<Statfs> {
        let stat = sys::fstatfs(self.root.as_raw_fd())?;
        Ok(stat)
    }

    pub fn access(&self, ino: u64, mask: i32) -> io::Result<()> {
        let node = self.node(ino)?;
        let parent_fd = self.parent_fd(&node)?;
        let name = node_name(&node)?;
        self.verify_path_identity(&node, parent_fd.as_raw_fd(), name)?;
        sys::faccessat(parent_fd.as_raw_fd(), name, mask, 0)
    }

    pub fn forget(&self, ino: u64, nlookup: u64) {
        if ino == ROOT_INO {
            return;
        }
        let mut nodes = self.nodes.write().unwrap();
        let remove = match nodes.lookup_counts.get_mut(&ino) {
            Some(count) => {
                *count = count.saturating_sub(nlookup);
                *count == 0
            }
            None => false,
        };
        if remove {
            if let Some(node) = nodes.by_ino.remove(&ino) {
                if let Some(identity) = node.identity {
                    if nodes.by_identity.get(&identity) == Some(&ino) {
                        nodes.by_identity.remove(&identity);
                    }
                }
            }
            nodes.lookup_counts.remove(&ino);
        }
    }

    fn snapshot_directory(&self, ino: u64, fd: i32) -> io::Result<Vec<DirectoryEntry>> {
        let entries = sys::read_dir(fd)?;
        let parent = self.node(ino)?.parent;
        let mut result = Vec::with_capacity(entries.len() + 2);
        result.push(DirectoryEntry {
            ino,
            name: OsString::from("."),
            kind: NodeKind::Directory,
            offset: 1,
        });
        result.push(DirectoryEntry {
            ino: parent,
            name: OsString::from(".."),
            kind: NodeKind::Directory,
            offset: 2,
        });
        for (index, entry) in entries.into_iter().enumerate() {
            let kind = if entry.kind == NodeKind::Other {
                sys::fstatat(fd, &entry.raw_name, false)
                    .map(|stat| NodeKind::from_mode(stat.mode))
                    .unwrap_or(NodeKind::Other)
            } else {
                entry.kind
            };
            let child_ino = match self.intern_from_dir(ino, &entry.raw_name, kind) {
                Ok(child) => child,
                Err(_) => continue,
            };
            result.push(DirectoryEntry {
                ino: child_ino,
                name: OsString::from_vec(entry.raw_name.as_bytes().to_vec()),
                kind,
                offset: index as i64 + 3,
            });
        }
        Ok(result)
    }

    fn intern_from_dir(
        &self,
        parent: u64,
        name: &std::ffi::CStr,
        kind: NodeKind,
    ) -> io::Result<u64> {
        let parent_node = self.node(parent)?;
        let parent_fd = self.dir_fd(&parent_node)?;
        let stat = sys::fstatat(parent_fd.as_raw_fd(), name, false)?;
        let ino = self.intern(parent, name.to_owned(), &stat)?;
        if kind != NodeKind::from_mode(stat.mode) {
            self.update_kind(ino, NodeKind::from_mode(stat.mode));
        }
        Ok(ino)
    }

    fn intern(&self, parent: u64, name: CString, stat: &Stat) -> io::Result<u64> {
        let identity = (stat.dev, stat.ino);
        let kind = NodeKind::from_mode(stat.mode);
        let mut nodes = self.nodes.write().unwrap();
        if let Some(ino) = nodes.by_identity.get(&identity).copied() {
            let entry = nodes.by_ino.entry(ino).or_insert_with(|| {
                Arc::new(Node {
                    ino,
                    parent,
                    name: Some(name.clone()),
                    kind,
                    identity: Some(identity),
                    dir: None,
                    file: None,
                })
            });
            if entry.parent != parent || entry.name.as_deref() != Some(name.as_c_str()) {
                *entry = Arc::new(Node {
                    ino,
                    parent,
                    name: Some(name),
                    kind,
                    identity: Some(identity),
                    dir: entry.dir.clone(),
                    file: entry.file.clone(),
                });
            }
            return Ok(ino);
        }
        let ino = self
            .next_ino
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if ino == u64::MAX {
            return Err(io::Error::other("inode space exhausted"));
        }
        let node = Node {
            ino,
            parent,
            name: Some(name),
            kind,
            identity: Some(identity),
            dir: None,
            file: None,
        };
        nodes.by_identity.insert(identity, ino);
        nodes.by_ino.insert(ino, Arc::new(node));
        Ok(ino)
    }

    fn update_kind(&self, ino: u64, kind: NodeKind) {
        let mut nodes = self.nodes.write().unwrap();
        if let Some(node) = nodes.by_ino.get(&ino).cloned() {
            if node.kind != kind {
                nodes.by_ino.insert(
                    ino,
                    Arc::new(Node {
                        ino: node.ino,
                        parent: node.parent,
                        name: node.name.clone(),
                        kind,
                        identity: node.identity,
                        dir: node.dir.clone(),
                        file: node.file.clone(),
                    }),
                );
            }
        }
    }

    fn attach_file(&self, ino: u64, file: Arc<File>) {
        let mut nodes = self.nodes.write().unwrap();
        if let Some(node) = nodes.by_ino.get(&ino).cloned() {
            if node.file.is_none() {
                nodes.by_ino.insert(
                    ino,
                    Arc::new(Node {
                        ino: node.ino,
                        parent: node.parent,
                        name: node.name.clone(),
                        kind: node.kind,
                        identity: node.identity,
                        dir: node.dir.clone(),
                        file: Some(file),
                    }),
                );
            }
        }
    }

    fn note_lookup(&self, ino: u64) {
        let mut nodes = self.nodes.write().unwrap();
        *nodes.lookup_counts.entry(ino).or_insert(0) += 1;
    }

    fn invalidate(&self, parent: u64, name: &std::ffi::CStr, preserve_identity: bool) {
        let mut nodes = self.nodes.write().unwrap();
        let removed = nodes
            .by_ino
            .values()
            .find(|node| node.parent == parent && node.name.as_deref() == Some(name))
            .cloned();
        if let Some(node) = removed {
            if !preserve_identity {
                if let Some(identity) = node.identity {
                    if nodes.by_identity.get(&identity) == Some(&node.ino) {
                        nodes.by_identity.remove(&identity);
                    }
                }
            }
            nodes.lookup_counts.remove(&node.ino);
        }
    }

    fn verify_path_identity(&self, node: &Node, parent_fd: i32, name: &CStr) -> io::Result<()> {
        let Some(expected) = node.identity else {
            return Ok(());
        };
        let stat = sys::fstatat(parent_fd, name, false)?;
        if (stat.dev, stat.ino) != expected {
            return Err(errno(libc::ESTALE));
        }
        Ok(())
    }

    fn attributes(&self, ino: u64) -> io::Result<Attributes> {
        let node = self.node(ino)?;
        let stat = if node.is_root() {
            sys::fstat(self.root.as_raw_fd())?
        } else {
            let from_path = self.parent_fd(&node).and_then(|parent_fd| {
                sys::fstatat(parent_fd.as_raw_fd(), node_name(&node)?, false)
            });
            match from_path {
                Ok(stat) => stat,
                Err(path_error) => match &node.file {
                    Some(file) => sys::fstat(file.as_raw_fd()).map_err(|_| path_error)?,
                    None => return Err(path_error),
                },
            }
        };
        Ok(Attributes {
            ino,
            kind: NodeKind::from_mode(stat.mode),
            stat,
        })
    }

    fn node(&self, ino: u64) -> io::Result<Arc<Node>> {
        self.nodes
            .read()
            .unwrap()
            .by_ino
            .get(&ino)
            .cloned()
            .ok_or_else(|| errno(libc::ESTALE))
    }

    fn parent_fd(&self, node: &Node) -> io::Result<Arc<File>> {
        if node.is_root() {
            return Ok(self.root.clone());
        }
        let parent = self.node(node.parent)?;
        self.dir_fd(&parent)
    }

    fn dir_fd(&self, node: &Node) -> io::Result<Arc<File>> {
        if let Some(dir) = &node.dir {
            return Ok(dir.clone());
        }
        let parent = self.node(node.parent)?;
        let parent_fd = self.dir_fd(&parent)?;
        let name = node_name(node)?;
        let dir = Arc::new(sys::open_dir_at(parent_fd.as_raw_fd(), name)?);
        let mut nodes = self.nodes.write().unwrap();
        if let Some(existing) = nodes.by_ino.get(&node.ino).cloned() {
            if existing.dir.is_none() {
                let replacement = Arc::new(Node {
                    ino: existing.ino,
                    parent: existing.parent,
                    name: existing.name.clone(),
                    kind: existing.kind,
                    identity: existing.identity,
                    dir: Some(dir.clone()),
                    file: existing.file.clone(),
                });
                nodes.by_ino.insert(node.ino, replacement);
            }
        }
        Ok(dir)
    }

    fn open_node(&self, node: &Node, flags: i32) -> io::Result<File> {
        if node.is_root() {
            return sys::open_dir_path(&self.source).map_err(|_| errno(libc::EACCES));
        }
        let name = node_name(node)?;
        match self.parent_fd(node) {
            Ok(parent_fd) => {
                self.verify_path_identity(node, parent_fd.as_raw_fd(), name)?;
                sys::openat(
                    parent_fd.as_raw_fd(),
                    name,
                    flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    0,
                )
            }
            Err(path_error) => match &node.file {
                Some(file) => file.try_clone(),
                None => Err(path_error),
            },
        }
    }

    fn handle(&self, fh: u64) -> io::Result<Arc<Handle>> {
        self.handles
            .read()
            .unwrap()
            .get(&fh)
            .cloned()
            .ok_or_else(|| errno(libc::EBADF))
    }

    fn insert_handle(&self, ino: u64, kind: HandleKind) -> io::Result<u64> {
        let fh = self
            .next_handle
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.handles
            .write()
            .unwrap()
            .insert(fh, Arc::new(Handle { ino, kind }));
        Ok(fh)
    }

    fn ensure_writable(&self) -> io::Result<()> {
        if self.read_only {
            Err(errno(libc::EROFS))
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Statfs {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
    pub frsize: u32,
}

pub fn errno(code: i32) -> io::Error {
    io::Error::from_raw_os_error(code)
}

fn validate_component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(errno(libc::EACCES));
    }
    CString::new(bytes).map_err(|_| errno(libc::EINVAL))
}

fn node_name(node: &Node) -> io::Result<&std::ffi::CStr> {
    node.name.as_deref().ok_or_else(|| errno(libc::EACCES))
}

pub fn is_mountpoint(path: &Path) -> bool {
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(_) => return false,
    };
    let parent = match path.parent() {
        Some(parent) => parent,
        None => return false,
    };
    let path_meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return false,
    };
    let parent_meta = match std::fs::metadata(parent) {
        Ok(meta) => meta,
        Err(_) => return false,
    };
    use std::os::unix::fs::MetadataExt;
    path_meta.dev() != parent_meta.dev()
}

pub fn contains_path(source: &Path, path: &Path) -> io::Result<bool> {
    let source = source.canonicalize()?;
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    Ok(path == source || path.starts_with(&source))
}

pub fn raw_errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(libc::EIO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture() -> (tempfile::TempDir, Arc<Passthrough>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), b"hello world").unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/readme.md"), b"read me").unwrap();
        std::os::unix::fs::symlink("hello.txt", dir.path().join("link")).unwrap();
        let passthrough = Passthrough::open_source(dir.path(), false).unwrap();
        (dir, passthrough)
    }

    #[test]
    fn lookup_and_read_passthrough() {
        let (_dir, fs) = fixture();
        let attr = fs.lookup(ROOT_INO, OsStr::new("hello.txt")).unwrap();
        assert_eq!(attr.size(), 11);
        assert_eq!(attr.perm(), 0o644);
        let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
        let data = fs.read(fh, 0, 64).unwrap();
        assert_eq!(data, b"hello world");
        fs.release(fh).unwrap();
    }

    #[test]
    fn readdir_snapshot_contains_entries() {
        let (_dir, fs) = fixture();
        let fh = fs.opendir(ROOT_INO).unwrap();
        let entries = fs.readdir(fh, 0).unwrap();
        let names: Vec<String> = entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&".".to_string()));
        assert!(names.contains(&"..".to_string()));
        assert!(names.contains(&"hello.txt".to_string()));
        assert!(names.contains(&"docs".to_string()));
        assert!(names.contains(&"link".to_string()));
        assert_eq!(
            entries.iter().find(|e| e.name == "link").unwrap().kind,
            NodeKind::Symlink
        );
        fs.releasedir(fh).unwrap();
    }

    #[test]
    fn symlink_is_exposed_without_following_it() {
        let (_dir, fs) = fixture();
        let attr = fs.lookup(ROOT_INO, OsStr::new("link")).unwrap();
        assert_eq!(attr.kind, NodeKind::Symlink);
        let target = fs.readlink(attr.ino).unwrap();
        assert_eq!(target, b"hello.txt");
    }

    #[test]
    fn create_write_truncate_rename_and_unlink() {
        let (dir, fs) = fixture();
        let docs = fs.lookup(ROOT_INO, OsStr::new("docs")).unwrap();
        let (attr, fh) = fs
            .create(docs.ino, OsStr::new("new.txt"), 0o640, libc::O_RDWR)
            .unwrap();
        assert_eq!(attr.kind, NodeKind::File);
        assert_eq!(fs.write(fh, 0, b"abcdef").unwrap(), 6);
        fs.fsync(fh, false).unwrap();
        fs.release(fh).unwrap();
        let set = SetAttributes {
            size: Some(3),
            ..SetAttributes::default()
        };
        assert_eq!(fs.setattr(attr.ino, set).unwrap().size(), 3);
        fs.rename(
            docs.ino,
            OsStr::new("new.txt"),
            ROOT_INO,
            OsStr::new("moved.txt"),
            false,
            false,
        )
        .unwrap();
        let moved = fs.lookup(ROOT_INO, OsStr::new("moved.txt")).unwrap();
        assert_eq!(moved.size(), 3);
        assert_eq!(std::fs::read(dir.path().join("moved.txt")).unwrap(), b"abc");
        fs.unlink(ROOT_INO, OsStr::new("moved.txt")).unwrap();
        assert!(fs.lookup(ROOT_INO, OsStr::new("moved.txt")).is_err());
    }

    #[test]
    fn hardlinks_share_an_inode() {
        let (_dir, fs) = fixture();
        let original = fs.lookup(ROOT_INO, OsStr::new("hello.txt")).unwrap();
        let linked = fs
            .link(original.ino, ROOT_INO, OsStr::new("hard.txt"))
            .unwrap();
        assert_eq!(original.ino, linked.ino);
        assert_eq!(linked.stat.nlink, 2);
    }

    #[test]
    fn path_traversal_components_are_rejected() {
        let (_dir, fs) = fixture();
        for name in ["..", ".", "a/b", ""] {
            assert!(
                fs.lookup(ROOT_INO, OsStr::new(name)).is_err(),
                "accepted {name:?}"
            );
        }
        assert!(fs
            .symlink(
                ROOT_INO,
                OsStr::new("escape"),
                OsStr::new("../../etc/passwd")
            )
            .is_ok());
        assert!(fs.lookup(ROOT_INO, OsStr::new("escape")).is_ok());
    }

    #[test]
    fn read_only_rejects_all_mutation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), b"data").unwrap();
        let fs = Passthrough::open_source(dir.path(), true).unwrap();
        assert_eq!(
            fs.mkdir(ROOT_INO, OsStr::new("dir"), 0o755)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        let attr = fs.lookup(ROOT_INO, OsStr::new("file")).unwrap();
        assert!(fs.open(attr.ino, libc::O_WRONLY).is_err());
        assert!(fs.unlink(ROOT_INO, OsStr::new("file")).is_err());
        let set = SetAttributes {
            mode: Some(0o600),
            ..SetAttributes::default()
        };
        assert!(fs.setattr(attr.ino, set).is_err());
        assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"data");
    }

    #[test]
    fn write_handles_are_independent_of_rename() {
        let (dir, fs) = fixture();
        let attr = fs.lookup(ROOT_INO, OsStr::new("hello.txt")).unwrap();
        let fh = fs.open(attr.ino, libc::O_RDWR).unwrap();
        fs.rename(
            ROOT_INO,
            OsStr::new("hello.txt"),
            ROOT_INO,
            OsStr::new("renamed.txt"),
            false,
            false,
        )
        .unwrap();
        assert_eq!(fs.write(fh, 0, b"HELLO").unwrap(), 5);
        fs.release(fh).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("renamed.txt")).unwrap(),
            b"HELLO world"
        );
    }

    #[test]
    fn statfs_reports_real_capacity() {
        let (_dir, fs) = fixture();
        let stat = fs.statfs().unwrap();
        assert!(stat.blocks > 0);
        assert!(stat.bsize > 0);
        assert!(stat.namelen > 0);
    }

    #[test]
    fn nested_lookup_uses_parent_descriptors() {
        let (_dir, fs) = fixture();
        let docs = fs.lookup(ROOT_INO, OsStr::new("docs")).unwrap();
        let readme = fs.lookup(docs.ino, OsStr::new("readme.md")).unwrap();
        let fh = fs.open(readme.ino, libc::O_RDONLY).unwrap();
        assert_eq!(fs.read(fh, 0, 100).unwrap(), b"read me");
        fs.release(fh).unwrap();
    }

    #[test]
    fn concurrent_reads_and_writes_remain_consistent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("counter"), vec![0u8; 4096]).unwrap();
        let fs = Passthrough::open_source(dir.path(), false).unwrap();
        let attr = fs.lookup(ROOT_INO, OsStr::new("counter")).unwrap();
        let mut threads = Vec::new();
        for _ in 0..8 {
            let fs = fs.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    let fh = fs.open(attr.ino, libc::O_RDWR).unwrap();
                    let data = fs.read(fh, 0, 4096).unwrap();
                    assert_eq!(data.len(), 4096);
                    fs.write(fh, 0, &data).unwrap();
                    fs.release(fh).unwrap();
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let mut file = std::fs::File::open(dir.path().join("counter")).unwrap();
        let mut contents = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut contents).unwrap();
        assert_eq!(contents.len(), 4096);
    }

    #[test]
    fn open_handle_survives_unlink() {
        let (dir, fs) = fixture();
        let attr = fs.lookup(ROOT_INO, OsStr::new("hello.txt")).unwrap();
        let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
        fs.unlink(ROOT_INO, OsStr::new("hello.txt")).unwrap();
        assert_eq!(fs.read(fh, 0, 5).unwrap(), b"hello");
        fs.release(fh).unwrap();
        assert!(!dir.path().join("hello.txt").exists());
    }

    #[test]
    fn opens_via_lookup_path_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), b"data").unwrap();
        let fs = Passthrough::open_source(dir.path(), false).unwrap();
        let attr = fs.lookup(ROOT_INO, OsStr::new("file")).unwrap();
        let mut handle = std::fs::File::create(dir.path().join("out")).unwrap();
        handle.write_all(b"x").unwrap();
        assert!(fs.lookup(ROOT_INO, OsStr::new("missing")).is_err());
        assert_eq!(attr.size(), 4);
    }
}
#[cfg(test)]
mod debug_tests {
    use super::*;

    #[test]
    fn inode_numbers_are_not_reused_after_unlink() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"a").unwrap();
        std::fs::write(dir.path().join("b"), b"b").unwrap();
        let fs = Passthrough::open_source(dir.path(), false).unwrap();
        let a = fs.lookup(ROOT_INO, OsStr::new("a")).unwrap();
        let b = fs.lookup(ROOT_INO, OsStr::new("b")).unwrap();
        fs.unlink(ROOT_INO, OsStr::new("a")).unwrap();
        fs.invalidate(
            ROOT_INO,
            std::ffi::CString::new("b").unwrap().as_c_str(),
            false,
        );
        let _ = b;
        let c = fs
            .create(ROOT_INO, OsStr::new("c"), 0o644, libc::O_RDWR)
            .unwrap();
        assert!(c.0.ino > a.ino);
    }
}
