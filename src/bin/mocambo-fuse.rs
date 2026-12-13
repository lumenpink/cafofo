//! Drive Mocambo montado no Linux via FUSE (ADR-006 decisão 5,
//! #61): árvore completa, pasta fixada com cache integral, resto sob
//! demanda. Casca fina sobre `mocambo::drive::DriveCore` — toda a
//! semântica (fila offline, conflito, tombstone) mora no núcleo.
//!
//! Uso:
//!   MOCAMBO_TOKEN=<token de serviço rw> mocambo-fuse \
//!     --server https://mocambo.exemplo \
//!     --mountpoint ~/Mocambo \
//!     --cache-dir ~/.cache/mocambo-drive \
//!     --device-id notebook
//!
//! Token só por ambiente, nunca por argumento (visível em `ps`).
//! Requer `fusermount3` do sistema. Desmontar: `fusermount3 -u
//! ~/Mocambo`. Lock de arquivo (flock) não é suportado nesta fatia.

use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow,
};
use mocambo::drive::{DriveConfig, DriveCore, DriveError, HttpRemote, Node};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Errnos do Linux (binário é Linux-only por definição).
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const EEXIST: i32 = 17;
const ENOTDIR: i32 = 20;
const EISDIR: i32 = 21;
const EINVAL: i32 = 22;
const ENOTEMPTY: i32 = 39;
const EPERM: i32 = 1;

const TTL: Duration = Duration::from_secs(1);
const ROOT_INO: u64 = 1;

fn errno(err: &DriveError) -> i32 {
    match err {
        DriveError::NotFound => ENOENT,
        DriveError::NotCached => EIO,
        DriveError::IsDir => EISDIR,
        DriveError::NotDir => ENOTDIR,
        DriveError::Exists => EEXIST,
        DriveError::NotEmpty => ENOTEMPTY,
        DriveError::NotPermitted => EPERM,
        DriveError::InvalidPath => EINVAL,
        DriveError::Remote(_) | DriveError::Io(_) => EIO,
    }
}

struct MocamboFs {
    core: DriveCore<HttpRemote>,
    /// Inode estável por caminho enquanto o processo vive.
    inos: HashMap<String, u64>,
    paths: HashMap<u64, String>,
    next_ino: u64,
    uid: u32,
    gid: u32,
}

impl MocamboFs {
    fn new(core: DriveCore<HttpRemote>) -> Self {
        let mut inos = HashMap::new();
        let mut paths = HashMap::new();
        inos.insert(String::new(), ROOT_INO);
        paths.insert(ROOT_INO, String::new());
        // SAFETY: getuid/getgid não falham e não têm pré-condição.
        let (uid, gid) = unsafe { (libc_getuid(), libc_getgid()) };
        Self {
            core,
            inos,
            paths,
            next_ino: ROOT_INO + 1,
            uid,
            gid,
        }
    }

    fn ino_for(&mut self, path: &str) -> u64 {
        if let Some(ino) = self.inos.get(path) {
            return *ino;
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        self.inos.insert(path.to_string(), ino);
        self.paths.insert(ino, path.to_string());
        ino
    }

    fn path_of(&self, ino: u64) -> Option<String> {
        self.paths.get(&ino).cloned()
    }

    fn child_path(&self, parent: u64, name: &OsStr) -> Option<String> {
        let parent = self.path_of(parent)?;
        let name = name.to_str()?;
        if name.contains('/') || name == "." || name == ".." {
            return None;
        }
        Some(if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        })
    }

    fn attr(&mut self, node: &Node) -> FileAttr {
        let ino = self.ino_for(&node.path);
        let mtime = if node.mtime_ms > 0 {
            UNIX_EPOCH + Duration::from_millis(node.mtime_ms as u64)
        } else {
            SystemTime::now()
        };
        FileAttr {
            ino,
            size: node.size,
            blocks: node.size.div_ceil(512),
            atime: mtime,
            mtime,
            ctime: mtime,
            crtime: mtime,
            kind: if node.is_dir {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: if node.is_dir { 0o755 } else { 0o644 },
            nlink: if node.is_dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            flags: 0,
            blksize: 4096,
        }
    }
}

// getuid/getgid via libc sem depender da crate libc só para isso.
extern "C" {
    fn getuid() -> u32;
    fn getgid() -> u32;
}
unsafe fn libc_getuid() -> u32 {
    getuid()
}
unsafe fn libc_getgid() -> u32 {
    getgid()
}

impl Filesystem for MocamboFs {
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let Some(path) = self.child_path(parent, name) else {
            reply.error(EINVAL);
            return;
        };
        match self.core.stat(&path) {
            Ok(node) => {
                let attr = self.attr(&node);
                reply.entry(&TTL, &attr, 0);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        match self.core.stat(&path) {
            Ok(node) => {
                let attr = self.attr(&node);
                reply.attr(&TTL, &attr);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        // Só truncate tem efeito; permissão/dono/horário são da
        // montagem, não do depósito — aceitos sem fingir persistência.
        if let Some(size) = size {
            if let Err(e) = self.core.truncate(&path, size) {
                reply.error(errno(&e));
                return;
            }
        }
        match self.core.stat(&path) {
            Ok(node) => {
                let attr = self.attr(&node);
                reply.attr(&TTL, &attr);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let Some(path) = self.child_path(parent, name) else {
            reply.error(EINVAL);
            return;
        };
        match self.core.mkdir(&path).and_then(|()| self.core.stat(&path)) {
            Ok(node) => {
                let attr = self.attr(&node);
                reply.entry(&TTL, &attr, 0);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        let Some(path) = self.child_path(parent, name) else {
            reply.error(EINVAL);
            return;
        };
        match self.core.unlink(&path) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        let Some(path) = self.child_path(parent, name) else {
            reply.error(EINVAL);
            return;
        };
        match self.core.rmdir(&path) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        let (Some(from), Some(to)) = (
            self.child_path(parent, name),
            self.child_path(newparent, newname),
        ) else {
            reply.error(EINVAL);
            return;
        };
        match self.core.rename(&from, &to) {
            Ok(()) => {
                // Inodes acompanham o caminho novo.
                let moved: Vec<(String, u64)> = self
                    .inos
                    .iter()
                    .filter(|(p, _)| *p == &from || p.starts_with(&format!("{from}/")))
                    .map(|(p, ino)| (p.clone(), *ino))
                    .collect();
                for (old, ino) in moved {
                    let new = format!("{to}{}", &old[from.len()..]);
                    self.inos.remove(&old);
                    self.inos.insert(new.clone(), ino);
                    self.paths.insert(ino, new);
                }
                reply.ok();
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn open(&mut self, _req: &Request<'_>, ino: u64, _flags: i32, reply: ReplyOpen) {
        if self.path_of(ino).is_some() {
            reply.opened(0, 0);
        } else {
            reply.error(ENOENT);
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        match self.core.read(&path, offset.max(0) as u64, size as usize) {
            Ok(bytes) => reply.data(&bytes),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        match self.core.write(&path, offset.max(0) as u64, data) {
            Ok(written) => reply.written(written as u32),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn flush(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _lock_owner: u64,
        reply: ReplyEmpty,
    ) {
        self.core.flush();
        reply.ok();
    }

    fn release(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.core.flush();
        reply.ok();
    }

    fn fsync(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.core.flush();
        reply.ok();
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        let children = match self.core.list(&path) {
            Ok(children) => children,
            Err(e) => {
                reply.error(errno(&e));
                return;
            }
        };
        let mut entries: Vec<(u64, FileType, String)> = vec![
            (ino, FileType::Directory, ".".to_string()),
            (ROOT_INO, FileType::Directory, "..".to_string()),
        ];
        for child in &children {
            let child_ino = self.ino_for(&child.path);
            entries.push((
                child_ino,
                if child.is_dir {
                    FileType::Directory
                } else {
                    FileType::RegularFile
                },
                child.name.clone(),
            ));
        }
        for (index, (entry_ino, kind, name)) in
            entries.into_iter().enumerate().skip(offset as usize)
        {
            if reply.add(entry_ino, (index + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        let Some(path) = self.child_path(parent, name) else {
            reply.error(EINVAL);
            return;
        };
        // create sobre existente é open comum (O_CREAT sem O_EXCL).
        let result = match self.core.create(&path) {
            Ok(()) | Err(DriveError::Exists) => self.core.stat(&path),
            Err(e) => Err(e),
        };
        match result {
            Ok(node) => {
                let attr = self.attr(&node);
                reply.created(&TTL, &attr, 0, 0, 0);
            }
            Err(e) => reply.error(errno(&e)),
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "uso: MOCAMBO_TOKEN=<token rw> mocambo-fuse --server <url> \
         --mountpoint <pasta> [--cache-dir <pasta>] [--device-id <nome>]"
    );
    std::process::exit(2);
}

fn main() {
    let mut server: Option<String> = None;
    let mut mountpoint: Option<PathBuf> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut device_id = "linux".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--server" => server = Some(value()),
            "--mountpoint" => mountpoint = Some(PathBuf::from(value())),
            "--cache-dir" => cache_dir = Some(PathBuf::from(value())),
            "--device-id" => device_id = value(),
            _ => usage(),
        }
    }
    let (Some(server), Some(mountpoint)) = (server, mountpoint) else {
        usage()
    };
    let token = std::env::var("MOCAMBO_TOKEN").unwrap_or_default();
    if token.is_empty() {
        eprintln!(
            "MOCAMBO_TOKEN vazio: crie um token de serviço rw \
             (mocambo create-service-token --user <usuária> --scope rw)"
        );
        std::process::exit(2);
    }
    let cache_dir = cache_dir.unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".cache/mocambo-drive")
    });
    if let Err(e) = std::fs::create_dir_all(&mountpoint) {
        eprintln!("ponto de montagem {}: {e}", mountpoint.display());
        std::process::exit(1);
    }
    let remote = match HttpRemote::new(&server, &token, &device_id) {
        Ok(remote) => remote,
        Err(e) => {
            eprintln!("cliente HTTP: {e}");
            std::process::exit(1);
        }
    };
    let core = match DriveCore::open(
        remote,
        DriveConfig {
            cache_dir,
            device_id,
            refresh_ttl_ms: 30_000,
        },
    ) {
        Ok(core) => core,
        Err(e) => {
            eprintln!("cache local: {e}");
            std::process::exit(1);
        }
    };
    core.refresh(true);
    eprintln!(
        "mocambo-fuse: montando {} ({} pendentes na fila offline)",
        mountpoint.display(),
        core.pending_count()
    );
    let options = vec![
        MountOption::FSName("mocambo".to_string()),
        MountOption::Subtype("mocambo".to_string()),
        MountOption::AutoUnmount,
        MountOption::DefaultPermissions,
    ];
    if let Err(e) = fuser::mount2(MocamboFs::new(core), &mountpoint, &options) {
        eprintln!("montagem falhou: {e} (fusermount3 instalado? /dev/fuse acessível?)");
        std::process::exit(1);
    }
}
