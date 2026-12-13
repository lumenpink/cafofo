use crate::db::{Database, SharePermission, ShareRecord};
use crate::indexer::IndexerHandle;
use crate::pipelines::{note_server_change, PipelinesConfig};
use dav_server::davpath::DavPath;
use dav_server::fs::{
    DavDirEntry, DavFile, DavFileSystem, DavMetaData, DavProp, FsError, FsFuture, FsResult,
    FsStream, OpenOptions, ReadDirMeta,
};
use dav_server::localfs::LocalFs;
use futures_util::future::FutureExt;
use futures_util::stream::{self, StreamExt};
use http::StatusCode;
use sha2::{Digest, Sha256};
use std::fmt::Debug;
use std::fs::File;
use std::io::{BufReader, Read, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::Notify;

pub const SHARED_MOUNT_NAME: &str = "Compartilhados";

#[derive(Clone, Debug)]
struct VirtualDirMeta {
    modified: SystemTime,
}

impl Default for VirtualDirMeta {
    fn default() -> Self {
        Self {
            modified: SystemTime::UNIX_EPOCH,
        }
    }
}

impl DavMetaData for VirtualDirMeta {
    fn len(&self) -> u64 {
        0
    }

    fn modified(&self) -> FsResult<SystemTime> {
        Ok(self.modified)
    }

    fn is_dir(&self) -> bool {
        true
    }
}

struct VirtualDirEntry {
    name: String,
    meta: VirtualDirMeta,
}

impl VirtualDirEntry {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            meta: VirtualDirMeta {
                modified: SystemTime::now(),
            },
        }
    }
}

impl DavDirEntry for VirtualDirEntry {
    fn name(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }

    fn metadata(&'_ self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta = self.meta.clone();
        async move { Ok(Box::new(meta) as Box<dyn DavMetaData>) }.boxed()
    }
}

#[derive(Clone)]
enum ResolvedTarget {
    UserRoot {
        sub_path: DavPath,
        canonical: String,
    },
    UserPath {
        sub_path: DavPath,
        canonical: String,
    },
    SharedVirtualRoot,
    SharedPath {
        slug: String,
        is_mount_root: bool,
        sub_path: DavPath,
        canonical: String,
        permission: SharePermission,
    },
}

impl ResolvedTarget {
    fn is_writable(&self) -> bool {
        match self {
            ResolvedTarget::UserRoot { .. } | ResolvedTarget::UserPath { .. } => true,
            ResolvedTarget::SharedVirtualRoot => false,
            ResolvedTarget::SharedPath { permission, .. } => *permission == SharePermission::Rw,
        }
    }

    fn is_protected_root(&self) -> bool {
        matches!(
            self,
            ResolvedTarget::UserRoot { .. }
                | ResolvedTarget::SharedVirtualRoot
                | ResolvedTarget::SharedPath {
                    is_mount_root: true,
                    ..
                }
        )
    }

    fn canonical_path(&self) -> Option<&str> {
        match self {
            ResolvedTarget::UserRoot { canonical, .. }
            | ResolvedTarget::UserPath { canonical, .. }
            | ResolvedTarget::SharedPath { canonical, .. } => Some(canonical.as_str()),
            ResolvedTarget::SharedVirtualRoot => None,
        }
    }
}

#[derive(Clone)]
pub struct UserScopedFs {
    storage_dir: PathBuf,
    user_local_fs: Arc<LocalFs>,
    db: Database,
    user_id: String,
    groups: Vec<String>,
    fuxico: Option<Arc<crate::fuxico::FuxicoClient>>,
    indexer: Option<IndexerHandle>,
    pipelines: Arc<PipelinesConfig>,
    pipeline_notify: Arc<Notify>,
    source: Option<String>,
    original_path: Option<String>,
}

impl UserScopedFs {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        storage_dir: PathBuf,
        user_root: PathBuf,
        db: Database,
        user_id: String,
        groups: Vec<String>,
        fuxico: Option<Arc<crate::fuxico::FuxicoClient>>,
        indexer: Option<IndexerHandle>,
        pipelines: Arc<PipelinesConfig>,
        pipeline_notify: Arc<Notify>,
        source: Option<String>,
        original_path: Option<String>,
    ) -> Box<Self> {
        let local_box = LocalFs::new(&user_root, false, false, false);
        let user_local_fs = Arc::new(*local_box);
        Box::new(Self {
            storage_dir,
            user_local_fs,
            db,
            user_id,
            groups,
            fuxico,
            indexer,
            pipelines,
            pipeline_notify,
            source,
            original_path,
        })
    }

    fn is_protected_pipeline_target(&self, target: &ResolvedTarget) -> bool {
        if let ResolvedTarget::UserPath { canonical, .. } = target {
            let prefix = format!("users/{}/", self.user_id);
            if let Some(rel) = canonical.strip_prefix(&prefix) {
                return self.pipelines.is_protected_dav_path(rel);
            }
        }
        false
    }

    fn wrap_write_file(&self, inner: Box<dyn DavFile>, canonical_path: String) -> Box<dyn DavFile> {
        Box::new(InterceptingFile {
            inner,
            db: self.db.clone(),
            storage_dir: self.storage_dir.clone(),
            canonical_path,
            user_id: self.user_id.clone(),
            indexer: self.indexer.clone(),
            pipelines: self.pipelines.clone(),
            pipeline_notify: self.pipeline_notify.clone(),
            source: self.source.clone(),
            original_path: self.original_path.clone(),
        })
    }

    fn shared_local_fs(&self, slug: &str) -> LocalFs {
        let root = self.storage_dir.join("shared").join(slug);
        *LocalFs::new(&root, false, false, false)
    }

    fn resolve(&self, path: &DavPath) -> FsResult<ResolvedTarget> {
        let rel = path.as_rel_ospath();
        let mut parts: Vec<String> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(os) => parts.push(os.to_string_lossy().to_string()),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(FsError::Forbidden);
                }
            }
        }

        if parts.is_empty() {
            return Ok(ResolvedTarget::UserRoot {
                sub_path: path.clone(),
                canonical: format!("users/{}", self.user_id),
            });
        }

        if parts[0] == SHARED_MOUNT_NAME {
            if parts.len() == 1 {
                return Ok(ResolvedTarget::SharedVirtualRoot);
            }
            let slug = &parts[1];
            let perm = self
                .db
                .resolve_shared_folder_permission(slug, &self.user_id, &self.groups)
                .map_err(|_| FsError::GeneralFailure)?
                .ok_or(FsError::Forbidden)?;

            let shared_dir = self.storage_dir.join("shared").join(slug);
            if !shared_dir.is_dir() {
                return Err(FsError::NotFound);
            }

            let rest = &parts[2..];
            let is_mount_root = rest.is_empty();
            let sub_dav_str = build_encoded_dav_path(rest, path.is_collection());
            let sub_path = DavPath::new(&sub_dav_str).map_err(|_| FsError::Forbidden)?;
            let canonical = if rest.is_empty() {
                format!("shared/{}", slug)
            } else {
                format!("shared/{}/{}", slug, rest.join("/"))
            };

            return Ok(ResolvedTarget::SharedPath {
                slug: slug.clone(),
                is_mount_root,
                sub_path,
                canonical,
                permission: perm,
            });
        }

        let canonical = format!("users/{}/{}", self.user_id, parts.join("/"));
        Ok(ResolvedTarget::UserPath {
            sub_path: path.clone(),
            canonical,
        })
    }

    fn revoke_affected_shares(&self, shares: Vec<ShareRecord>) {
        for s in shares {
            let _ = self.db.revoke_share(&s.token);
            if let Some(fuxico) = &self.fuxico {
                let fuxico = fuxico.clone();
                tokio::spawn(async move {
                    let _ = fuxico.revoke_share(&s.fuxico_slug).await;
                });
            }
        }
    }
}

fn build_encoded_dav_path(segments: &[String], is_collection: bool) -> String {
    if segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        push_percent_encoded(&mut out, seg.as_bytes());
    }
    if is_collection {
        out.push('/');
    }
    out
}

fn push_percent_encoded(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

impl DavFileSystem for UserScopedFs {
    fn open<'a>(
        &'a self,
        path: &'a DavPath,
        options: OpenOptions,
    ) -> FsFuture<'a, Box<dyn DavFile>> {
        async move {
            let target = self.resolve(path)?;
            let is_write = options.write || options.create || options.append || options.truncate;
            if is_write && (!target.is_writable() || target.is_protected_root()) {
                return Err(FsError::Forbidden);
            }
            match target {
                ResolvedTarget::SharedVirtualRoot => Err(FsError::Forbidden),
                ResolvedTarget::UserRoot { .. } => Err(FsError::Forbidden),
                ResolvedTarget::UserPath {
                    sub_path,
                    canonical,
                } => {
                    let file = self.user_local_fs.open(&sub_path, options).await?;
                    if is_write {
                        Ok(self.wrap_write_file(file, canonical))
                    } else {
                        Ok(file)
                    }
                }
                ResolvedTarget::SharedPath {
                    slug,
                    is_mount_root,
                    sub_path,
                    canonical,
                    ..
                } => {
                    if is_mount_root {
                        return Err(FsError::Forbidden);
                    }
                    let shared_fs = self.shared_local_fs(&slug);
                    let file = shared_fs.open(&sub_path, options).await?;
                    if is_write {
                        Ok(self.wrap_write_file(file, canonical))
                    } else {
                        Ok(file)
                    }
                }
            }
        }
        .boxed()
    }

    fn read_dir<'a>(
        &'a self,
        path: &'a DavPath,
        meta: ReadDirMeta,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        async move {
            let target = self.resolve(path)?;
            match target {
                ResolvedTarget::UserRoot { sub_path, .. } => {
                    let base_stream = self.user_local_fs.read_dir(&sub_path, meta).await?;
                    let shares = self
                        .db
                        .list_accessible_shared_folders(&self.user_id, &self.groups)
                        .unwrap_or_default();
                    if shares.is_empty() {
                        Ok(base_stream)
                    } else {
                        let extra = stream::iter(vec![Ok(Box::new(VirtualDirEntry::new(
                            SHARED_MOUNT_NAME,
                        ))
                            as Box<dyn DavDirEntry>)]);
                        Ok(Box::pin(base_stream.chain(extra)) as FsStream<Box<dyn DavDirEntry>>)
                    }
                }
                ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.read_dir(&sub_path, meta).await
                }
                ResolvedTarget::SharedVirtualRoot => {
                    let shares = self
                        .db
                        .list_accessible_shared_folders(&self.user_id, &self.groups)
                        .map_err(|_| FsError::GeneralFailure)?;
                    let entries: Vec<FsResult<Box<dyn DavDirEntry>>> = shares
                        .into_iter()
                        .filter(|s| self.storage_dir.join("shared").join(&s.slug).is_dir())
                        .map(|s| Ok(Box::new(VirtualDirEntry::new(s.slug)) as Box<dyn DavDirEntry>))
                        .collect();
                    Ok(Box::pin(stream::iter(entries)) as FsStream<Box<dyn DavDirEntry>>)
                }
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.read_dir(&sub_path, meta).await
                }
            }
        }
        .boxed()
    }

    fn metadata<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        async move {
            let target = self.resolve(path)?;
            match target {
                ResolvedTarget::UserRoot { sub_path, .. }
                | ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.metadata(&sub_path).await
                }
                ResolvedTarget::SharedVirtualRoot => {
                    Ok(Box::new(VirtualDirMeta::default()) as Box<dyn DavMetaData>)
                }
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.metadata(&sub_path).await
                }
            }
        }
        .boxed()
    }

    fn symlink_metadata<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.metadata(path)
    }

    fn create_dir<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let target = self.resolve(path)?;
            if !target.is_writable() || target.is_protected_root() {
                return Err(FsError::Forbidden);
            }
            match target {
                ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.create_dir(&sub_path).await
                }
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.create_dir(&sub_path).await
                }
                _ => Err(FsError::Forbidden),
            }
        }
        .boxed()
    }

    fn remove_dir<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let target = self.resolve(path)?;
            if !target.is_writable()
                || target.is_protected_root()
                || self.is_protected_pipeline_target(&target)
            {
                return Err(FsError::Forbidden);
            }
            let canonical = match &target {
                ResolvedTarget::UserPath {
                    sub_path,
                    canonical,
                } => {
                    self.user_local_fs.remove_dir(sub_path).await?;
                    canonical.clone()
                }
                ResolvedTarget::SharedPath {
                    slug,
                    sub_path,
                    canonical,
                    ..
                } => {
                    let shared_fs = self.shared_local_fs(slug);
                    shared_fs.remove_dir(sub_path).await?;
                    canonical.clone()
                }
                _ => return Err(FsError::Forbidden),
            };
            if let Ok(shares) = self.db.remove_path_or_prefix(&canonical) {
                self.revoke_affected_shares(shares);
            }
            // #64: remoção também é alteração da base.
            note_server_change(
                &self.db,
                &self.pipelines,
                &canonical,
                Some(&self.pipeline_notify),
            );
            Ok(())
        }
        .boxed()
    }

    fn remove_file<'a>(&'a self, path: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let target = self.resolve(path)?;
            if !target.is_writable() || target.is_protected_root() {
                return Err(FsError::Forbidden);
            }
            let canonical = match &target {
                ResolvedTarget::UserPath {
                    sub_path,
                    canonical,
                } => {
                    self.user_local_fs.remove_file(sub_path).await?;
                    canonical.clone()
                }
                ResolvedTarget::SharedPath {
                    slug,
                    sub_path,
                    canonical,
                    ..
                } => {
                    let shared_fs = self.shared_local_fs(slug);
                    shared_fs.remove_file(sub_path).await?;
                    canonical.clone()
                }
                _ => return Err(FsError::Forbidden),
            };
            if let Ok(shares) = self.db.remove_path_or_prefix(&canonical) {
                self.revoke_affected_shares(shares);
            }
            // #64: remoção também é alteração da base.
            note_server_change(
                &self.db,
                &self.pipelines,
                &canonical,
                Some(&self.pipeline_notify),
            );
            Ok(())
        }
        .boxed()
    }

    fn rename<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let src = self.resolve(from)?;
            let dst = self.resolve(to)?;
            if !src.is_writable()
                || !dst.is_writable()
                || src.is_protected_root()
                || dst.is_protected_root()
                || self.is_protected_pipeline_target(&src)
                || self.is_protected_pipeline_target(&dst)
            {
                return Err(FsError::Forbidden);
            }
            let (Some(from_canon), Some(to_canon)) = (src.canonical_path(), dst.canonical_path())
            else {
                return Err(FsError::Forbidden);
            };
            let from_canon = from_canon.to_string();
            let to_canon = to_canon.to_string();

            match (src, dst) {
                (
                    ResolvedTarget::UserPath { sub_path: f, .. },
                    ResolvedTarget::UserPath { sub_path: t, .. },
                ) => {
                    self.user_local_fs.rename(&f, &t).await?;
                }
                (
                    ResolvedTarget::SharedPath {
                        slug: s1,
                        sub_path: f,
                        ..
                    },
                    ResolvedTarget::SharedPath {
                        slug: s2,
                        sub_path: t,
                        ..
                    },
                ) if s1 == s2 => {
                    let shared_fs = self.shared_local_fs(&s1);
                    shared_fs.rename(&f, &t).await?;
                }
                _ => {
                    let src_phys = self.storage_dir.join(&from_canon);
                    let dst_phys = self.storage_dir.join(&to_canon);
                    if !src_phys.exists() {
                        return Err(FsError::NotFound);
                    }
                    if let Some(parent) = dst_phys.parent() {
                        if !parent.is_dir() {
                            return Err(FsError::NotFound);
                        }
                    }
                    if std::fs::rename(&src_phys, &dst_phys).is_err() {
                        if src_phys.is_file() {
                            std::fs::copy(&src_phys, &dst_phys)?;
                            std::fs::remove_file(&src_phys)?;
                        } else {
                            return Err(FsError::GeneralFailure);
                        }
                    }
                }
            }

            if let Ok(shares) = self.db.rename_path_or_prefix(&from_canon, &to_canon) {
                self.revoke_affected_shares(shares);
            }
            // #64: MOVE altera origem e destino.
            note_server_change(
                &self.db,
                &self.pipelines,
                &from_canon,
                Some(&self.pipeline_notify),
            );
            note_server_change(
                &self.db,
                &self.pipelines,
                &to_canon,
                Some(&self.pipeline_notify),
            );

            let dst_phys = self.storage_dir.join(&to_canon);
            if dst_phys.is_file() {
                if self.pipelines.is_pipeline_inbox_path(&to_canon) {
                    let _ = self.db.remove_path_or_prefix(&to_canon);
                    if let Some((rule, user_id, file_name)) =
                        self.pipelines.match_rule_for_canonical_path(&to_canon)
                    {
                        if let Some((total_size, hash)) = compute_size_and_sha256(&dst_phys) {
                            if total_size > 0 {
                                let _ = self.db.enqueue_pipeline_job(
                                    &rule.id,
                                    &user_id,
                                    &to_canon,
                                    &file_name,
                                    &hash,
                                    rule.max_attempts as i64,
                                );
                                self.pipeline_notify.notify_one();
                            }
                        }
                    }
                } else if let Some(indexer) = &self.indexer {
                    indexer.enqueue(crate::indexer::IndexTask {
                        storage_path: to_canon.clone(),
                        rel_path: PathBuf::from(&to_canon),
                    });
                }
            }

            Ok(())
        }
        .boxed()
    }

    fn copy<'a>(&'a self, from: &'a DavPath, to: &'a DavPath) -> FsFuture<'a, ()> {
        async move {
            let src = self.resolve(from)?;
            let dst = self.resolve(to)?;
            if !dst.is_writable() || src.is_protected_root() || dst.is_protected_root() {
                return Err(FsError::Forbidden);
            }
            let dst_canon = dst.canonical_path().map(str::to_string);
            let result = match (src, dst) {
                (
                    ResolvedTarget::UserPath { sub_path: f, .. },
                    ResolvedTarget::UserPath { sub_path: t, .. },
                ) => self.user_local_fs.copy(&f, &t).await,
                (
                    ResolvedTarget::SharedPath {
                        slug: s1,
                        sub_path: f,
                        ..
                    },
                    ResolvedTarget::SharedPath {
                        slug: s2,
                        sub_path: t,
                        ..
                    },
                ) if s1 == s2 => {
                    let shared_fs = self.shared_local_fs(&s1);
                    shared_fs.copy(&f, &t).await
                }
                _ => Err(FsError::Forbidden),
            };
            if result.is_ok() {
                if let Some(dst_canon) = &dst_canon {
                    // #64: COPY grava no destino.
                    note_server_change(
                        &self.db,
                        &self.pipelines,
                        dst_canon,
                        Some(&self.pipeline_notify),
                    );
                }
            }
            result
        }
        .boxed()
    }

    fn have_props<'a>(
        &'a self,
        path: &'a DavPath,
    ) -> Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        async move {
            match self.resolve(path) {
                Ok(ResolvedTarget::UserRoot { sub_path, .. })
                | Ok(ResolvedTarget::UserPath { sub_path, .. }) => {
                    self.user_local_fs.have_props(&sub_path).await
                }
                Ok(ResolvedTarget::SharedPath { slug, sub_path, .. }) => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.have_props(&sub_path).await
                }
                _ => false,
            }
        }
        .boxed()
    }

    fn patch_props<'a>(
        &'a self,
        path: &'a DavPath,
        patch: Vec<(bool, DavProp)>,
    ) -> FsFuture<'a, Vec<(StatusCode, DavProp)>> {
        async move {
            let target = self.resolve(path)?;
            if !target.is_writable() || target.is_protected_root() {
                return Err(FsError::Forbidden);
            }
            match target {
                ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.patch_props(&sub_path, patch).await
                }
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.patch_props(&sub_path, patch).await
                }
                _ => Err(FsError::Forbidden),
            }
        }
        .boxed()
    }

    fn get_props<'a>(&'a self, path: &'a DavPath, do_content: bool) -> FsFuture<'a, Vec<DavProp>> {
        async move {
            let target = self.resolve(path)?;
            match target {
                ResolvedTarget::UserRoot { sub_path, .. }
                | ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.get_props(&sub_path, do_content).await
                }
                ResolvedTarget::SharedVirtualRoot => Ok(Vec::new()),
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.get_props(&sub_path, do_content).await
                }
            }
        }
        .boxed()
    }

    fn get_prop<'a>(&'a self, path: &'a DavPath, prop: DavProp) -> FsFuture<'a, Vec<u8>> {
        async move {
            let target = self.resolve(path)?;
            match target {
                ResolvedTarget::UserRoot { sub_path, .. }
                | ResolvedTarget::UserPath { sub_path, .. } => {
                    self.user_local_fs.get_prop(&sub_path, prop).await
                }
                ResolvedTarget::SharedVirtualRoot => Err(FsError::NotFound),
                ResolvedTarget::SharedPath { slug, sub_path, .. } => {
                    let shared_fs = self.shared_local_fs(&slug);
                    shared_fs.get_prop(&sub_path, prop).await
                }
            }
        }
        .boxed()
    }

    fn get_quota(&'_ self) -> FsFuture<'_, (u64, Option<u64>)> {
        self.user_local_fs.get_quota()
    }
}

pub struct InterceptingFile {
    inner: Box<dyn DavFile>,
    db: Database,
    storage_dir: PathBuf,
    canonical_path: String,
    user_id: String,
    indexer: Option<IndexerHandle>,
    pipelines: Arc<PipelinesConfig>,
    pipeline_notify: Arc<Notify>,
    source: Option<String>,
    original_path: Option<String>,
}

impl Debug for InterceptingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterceptingFile")
            .field("canonical_path", &self.canonical_path)
            .field("user_id", &self.user_id)
            .finish()
    }
}

impl DavFile for InterceptingFile {
    fn metadata(&'_ mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        self.inner.metadata()
    }

    fn write_buf(&'_ mut self, buf: Box<dyn bytes::Buf + Send>) -> FsFuture<'_, ()> {
        self.inner.write_buf(buf)
    }

    fn write_bytes(&'_ mut self, buf: bytes::Bytes) -> FsFuture<'_, ()> {
        self.inner.write_bytes(buf)
    }

    fn read_bytes(&'_ mut self, count: usize) -> FsFuture<'_, bytes::Bytes> {
        self.inner.read_bytes(count)
    }

    fn seek(&'_ mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        self.inner.seek(pos)
    }

    fn flush(&'_ mut self) -> FsFuture<'_, ()> {
        async move {
            self.inner.flush().await?;
            let full_path = self.storage_dir.join(&self.canonical_path);
            if full_path.is_file() {
                // #64: PUT gravado no servidor reinicia o silêncio.
                note_server_change(
                    &self.db,
                    &self.pipelines,
                    &self.canonical_path,
                    Some(&self.pipeline_notify),
                );
                if let Some((total_size, hash)) = compute_size_and_sha256(&full_path) {
                    if self.pipelines.is_pipeline_inbox_path(&self.canonical_path) {
                        if total_size > 0 {
                            if let Some((rule, user_id, file_name)) = self
                                .pipelines
                                .match_rule_for_canonical_path(&self.canonical_path)
                            {
                                let _ = self.db.enqueue_pipeline_job(
                                    &rule.id,
                                    &user_id,
                                    &self.canonical_path,
                                    &file_name,
                                    &hash,
                                    rule.max_attempts as i64,
                                );
                                self.pipeline_notify.notify_one();
                            }
                        }
                        return Ok(());
                    }

                    let file_name = Path::new(&self.canonical_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let mime = mime_guess::from_path(&full_path)
                        .first_or_octet_stream()
                        .to_string();

                    // Deduplicação no armazenamento via hardlink quando mesmo conteúdo já existir
                    if let Ok(Some(existing)) = self.db.get_file_by_hash(&hash) {
                        let existing_clean = existing
                            .storage_path
                            .trim_start_matches('/')
                            .trim_start_matches("dav/")
                            .trim_start_matches('/');
                        let existing_abs = self.storage_dir.join(existing_clean);
                        if existing_abs.is_file() && existing_abs != full_path {
                            let _ = std::fs::remove_file(&full_path);
                            let _ = std::fs::hard_link(&existing_abs, &full_path);
                        }
                    }

                    let inferred_source = self.source.clone().or_else(|| {
                        let path_lower = self.canonical_path.to_lowercase();
                        if path_lower.contains("/whatsapp") {
                            Some("WhatsApp".to_string())
                        } else if path_lower.contains("/camera") || path_lower.contains("/dcim") {
                            Some("Camera".to_string())
                        } else if path_lower.contains("/screenshot") {
                            Some("Screenshots".to_string())
                        } else if path_lower.contains("/telegram") {
                            Some("Telegram".to_string())
                        } else if path_lower.contains("/download") {
                            Some("Download".to_string())
                        } else {
                            None
                        }
                    });

                    let _ = self.db.record_file_with_metadata(
                        &self.user_id,
                        &self.canonical_path,
                        &file_name,
                        total_size,
                        &hash,
                        &mime,
                        inferred_source.as_deref(),
                        self.original_path.as_deref(),
                    );

                    if let Some(indexer) = &self.indexer {
                        indexer.enqueue(crate::indexer::IndexTask {
                            storage_path: self.canonical_path.clone(),
                            rel_path: PathBuf::from(&self.canonical_path),
                        });
                    }
                }
            }
            Ok(())
        }
        .boxed()
    }
}

fn compute_size_and_sha256(path: &Path) -> Option<(i64, String)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut total_size = 0i64;
    while let Ok(n) = reader.read(&mut buffer) {
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total_size += n as i64;
    }
    Some((total_size, hex::encode(hasher.finalize())))
}
