use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::{Arc, Mutex};

use ext4_view::{Ext4, Ext4Error, FileType, Metadata, Path as Ext4Path, PathBuf as Ext4PathBuf, Timestamp};
use thiserror::Error;

use crate::aligned::{AlignedBlockReader, BlockSource};
use crate::superblock::Ext4SuperblockInfo;

/// Windows `FILE_ATTRIBUTE_*` bitmask constants (matching `winnt.h`).
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

/// 100-nanosecond ticks between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
const TICKS_PER_SEC: u64 = 10_000_000;

#[derive(Debug, Error)]
pub enum Ext4FsError {
    #[error("path not found: {0}")]
    NotFound(String),
    #[error("not a directory: {0}")]
    NotADirectory(String),
    #[error("is a directory: {0}")]
    IsADirectory(String),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("filesystem is read-only")]
    ReadOnly,
    #[error("unsupported ext4 feature: {0}")]
    UnsupportedFeature(String),
    #[error("corrupt or unreadable ext4 filesystem: {0}")]
    Corrupt(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Regular,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileAttributes {
    pub raw: u32,
}

impl FileAttributes {
    pub fn from_kind(kind: FileKind, is_dotfile: bool, hide_dotfiles: bool) -> Self {
        let mut raw = FILE_ATTRIBUTE_READONLY;
        if kind == FileKind::Directory {
            raw |= FILE_ATTRIBUTE_DIRECTORY;
        } else {
            raw |= FILE_ATTRIBUTE_ARCHIVE;
        }
        if hide_dotfiles && is_dotfile {
            raw |= FILE_ATTRIBUTE_HIDDEN;
        }
        Self { raw }
    }
}

#[derive(Debug, Clone)]
pub struct FileMetadata {
    pub canonical_path: String,
    pub kind: FileKind,
    pub size: u64,
    pub allocation_size: u64,
    pub attributes: u32,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
    pub is_symlink: bool,
}

#[derive(Debug, Clone)]
pub struct DirEntryInfo {
    pub name: String,
    pub metadata: FileMetadata,
}

#[derive(Debug, Clone)]
pub struct VolumeStats {
    pub label: String,
    pub uuid: String,
    pub fs_type: &'static str,
    pub block_size: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub needs_journal_recovery: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct MountOptions {
    /// Fall back to case-insensitive path resolution when an exact match is not found.
    pub case_insensitive: bool,
    /// Mark Linux dotfiles (`.bashrc`, etc.) with `FILE_ATTRIBUTE_HIDDEN`.
    pub hide_dotfiles: bool,
}

impl Default for MountOptions {
    fn default() -> Self {
        Self {
            case_insensitive: true,
            hide_dotfiles: true,
        }
    }
}

/// Private wrapper making `ext4_view::Ext4` (`Rc<Ext4Inner>`, `!Send + !Sync`) safe to move
/// across threads when exclusively guarded by a [`Mutex`].
///
/// # Safety
/// - The inner `Ext4` is constructed uniquely inside [`Ext4Volume::open`] with a `Send + Sync`
///   [`AlignedBlockReader`] and is never cloned out of the mutex.
/// - Every `ext4-view` handle (`File`, `ReadDir`, `DirEntry`) created from `&Ext4` is dropped
///   strictly before the `MutexGuard` is released, so no two threads ever access the internal
///   `Rc` refcount or `RefCell` caches concurrently.
struct SendExt4(Ext4);

unsafe impl Send for SendExt4 {}

/// Thread-safe, strictly read-only ext2/ext3/ext4 volume backed by `ext4-view`.
pub struct Ext4Volume {
    ext4: Mutex<SendExt4>,
    superblock: Ext4SuperblockInfo,
    options: MountOptions,
}

// Compile-time guarantee that Ext4Volume is genuinely Send + Sync.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Ext4Volume>();
};

impl Ext4Volume {
    /// Open an ext2/ext3/ext4 volume strictly read-only from any [`BlockSource`].
    ///
    /// When an internal journal needs recovery, `ext4-view` can redirect reads
    /// to committed journal blocks in memory. Unsupported journal formats can
    /// prevent opening. No recovery is written back, so [`Self::superblock`]
    /// still reports the on-disk recovery flag.
    pub fn open(source: Arc<dyn BlockSource>, options: MountOptions) -> Result<Self, Ext4FsError> {
        let reader = AlignedBlockReader::new(source);
        let sb = Ext4SuperblockInfo::probe(&reader)?.ok_or_else(|| {
            Ext4FsError::Corrupt("no valid ext2/ext3/ext4 superblock found at offset 1024".into())
        })?;

        let unsupported = sb.unsupported_incompat_features();
        if !unsupported.is_empty() {
            return Err(Ext4FsError::UnsupportedFeature(unsupported.join(", ")));
        }

        let ext4 = Ext4::load(Box::new(reader)).map_err(map_ext4_err_generic)?;
        Ok(Self {
            ext4: Mutex::new(SendExt4(ext4)),
            superblock: sb,
            options,
        })
    }

    pub fn superblock(&self) -> &Ext4SuperblockInfo {
        &self.superblock
    }

    pub fn volume_stats(&self) -> VolumeStats {
        let label = if self.superblock.label.is_empty() {
            format!("Linux {}", self.superblock.fs_type)
        } else {
            self.superblock.label.clone()
        };
        VolumeStats {
            label,
            uuid: self.superblock.uuid.clone(),
            fs_type: self.superblock.fs_type,
            block_size: self.superblock.block_size,
            total_bytes: self.superblock.total_bytes,
            free_bytes: self.superblock.free_bytes,
            needs_journal_recovery: self.superblock.needs_journal_recovery,
        }
    }

    /// Resolve a Windows-style or POSIX-style path to the exact on-disk POSIX path.
    pub fn resolve_path(&self, win_or_posix_path: &str) -> Result<String, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        resolve_path_locked(&guard.0, self.options, win_or_posix_path)
    }

    /// Fetch metadata for a path, resolving symlinks when possible and degrading gracefully
    /// to symlink metadata for dangling symlinks.
    pub fn metadata(&self, win_or_posix_path: &str) -> Result<FileMetadata, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        let resolved = resolve_path_locked(&guard.0, self.options, win_or_posix_path)?;
        metadata_exact_locked(&guard.0, &self.superblock, self.options, &resolved)
    }

    /// List entries inside a directory (excluding `.` and `..`; caller adds those if needed).
    pub fn read_dir(&self, win_or_posix_path: &str) -> Result<Vec<DirEntryInfo>, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        let ext4 = &guard.0;
        let resolved = resolve_path_locked(ext4, self.options, win_or_posix_path)?;
        let meta = metadata_exact_locked(ext4, &self.superblock, self.options, &resolved)?;
        if meta.kind != FileKind::Directory {
            return Err(Ext4FsError::NotADirectory(resolved));
        }

        let dir_path = Ext4Path::try_from(resolved.as_str())
            .map_err(|_| Ext4FsError::InvalidPath(resolved.clone()))?;
        let iter = ext4
            .read_dir(dir_path)
            .map_err(|e| map_ext4_err(e, &resolved))?;

        let mut results = Vec::new();
        for entry_res in iter {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            let name = match entry.file_name().as_str() {
                Ok(s) if s != "." && s != ".." && !s.is_empty() => s.to_string(),
                _ => continue,
            };
            let child_posix = join_posix(&resolved, &name);
            let child_meta = match metadata_exact_locked(ext4, &self.superblock, self.options, &child_posix) {
                Ok(m) => m,
                Err(_) => match entry.metadata() {
                    Ok(raw) => build_file_metadata(&self.superblock, self.options, &child_posix, &raw, raw.is_symlink()),
                    Err(_) => continue,
                },
            };
            results.push(DirEntryInfo {
                name,
                metadata: child_meta,
            });
        }
        Ok(results)
    }

    /// Read bytes from a regular file (or symlink to regular file) at `offset`.
    /// Returns the number of bytes read (`0` when `offset >= file_size`).
    pub fn read_file_at(
        &self,
        win_or_posix_path: &str,
        offset: u64,
        dst: &mut [u8],
    ) -> Result<usize, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        let resolved = resolve_path_locked(&guard.0, self.options, win_or_posix_path)?;
        read_file_at_exact_locked(&guard.0, &resolved, offset, dst)
    }

    /// Read bytes from an already-resolved canonical POSIX path at `offset`.
    pub fn read_file_at_exact(
        &self,
        canonical_posix_path: &str,
        offset: u64,
        dst: &mut [u8],
    ) -> Result<usize, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        read_file_at_exact_locked(&guard.0, canonical_posix_path, offset, dst)
    }

    /// Read the symlink target string if `path` is a symlink.
    pub fn read_link(&self, win_or_posix_path: &str) -> Result<String, Ext4FsError> {
        let guard = self.ext4.lock().unwrap_or_else(|e| e.into_inner());
        let resolved = resolve_path_locked(&guard.0, self.options, win_or_posix_path)?;
        let p = Ext4Path::try_from(resolved.as_str())
            .map_err(|_| Ext4FsError::InvalidPath(resolved.clone()))?;
        let target: Ext4PathBuf = guard
            .0
            .read_link(p)
            .map_err(|e| map_ext4_err(e, &resolved))?;
        Ok(target.display().to_string())
    }
}

fn resolve_path_locked(
    ext4: &Ext4,
    options: MountOptions,
    win_or_posix_path: &str,
) -> Result<String, Ext4FsError> {
    let normalized = normalize_input_path(win_or_posix_path)?;
    if normalized == "/" {
        return Ok(normalized);
    }

    // Fast path: exact match (using symlink_metadata so dangling symlinks still resolve).
    if let Ok(p) = Ext4Path::try_from(normalized.as_str()) {
        if ext4.symlink_metadata(p).is_ok() {
            return Ok(normalized);
        }
    }

    if !options.case_insensitive {
        return Err(Ext4FsError::NotFound(normalized));
    }

    // Component-by-component case-insensitive fallback.
    let mut current = String::from("/");
    for comp in normalized.trim_start_matches('/').split('/') {
        if comp.is_empty() {
            continue;
        }
        let direct = join_posix(&current, comp);
        if let Ok(p) = Ext4Path::try_from(direct.as_str()) {
            if ext4.symlink_metadata(p).is_ok() {
                current = direct;
                continue;
            }
        }

        let target_lower = comp.to_lowercase();
        let dir_path = Ext4Path::try_from(current.as_str())
            .map_err(|_| Ext4FsError::InvalidPath(current.clone()))?;
        let entries = ext4
            .read_dir(dir_path)
            .map_err(|e| map_ext4_err(e, &current))?;

        let mut matched: Option<String> = None;
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            if let Ok(name_str) = entry.file_name().as_str() {
                if name_str == "." || name_str == ".." {
                    continue;
                }
                if name_str.to_lowercase() == target_lower {
                    matched = Some(name_str.to_string());
                    break;
                }
            }
        }

        match matched {
            Some(real_name) => current = join_posix(&current, &real_name),
            None => return Err(Ext4FsError::NotFound(normalized)),
        }
    }

    Ok(current)
}

fn metadata_exact_locked(
    ext4: &Ext4,
    superblock: &Ext4SuperblockInfo,
    options: MountOptions,
    posix_path: &str,
) -> Result<FileMetadata, Ext4FsError> {
    let p = Ext4Path::try_from(posix_path)
        .map_err(|_| Ext4FsError::InvalidPath(posix_path.to_string()))?;

    let sym_meta = ext4
        .symlink_metadata(p)
        .map_err(|e| map_ext4_err(e, posix_path))?;

    let (effective_meta, is_symlink) = if sym_meta.is_symlink() {
        match ext4.metadata(p) {
            Ok(target_meta) => (target_meta, true),
            Err(_) => (sym_meta, true),
        }
    } else {
        (sym_meta, false)
    };

    Ok(build_file_metadata(superblock, options, posix_path, &effective_meta, is_symlink))
}

fn build_file_metadata(
    superblock: &Ext4SuperblockInfo,
    options: MountOptions,
    posix_path: &str,
    meta: &Metadata,
    is_symlink: bool,
) -> FileMetadata {
    let kind = match meta.file_type() {
        FileType::Directory => FileKind::Directory,
        FileType::Regular => FileKind::Regular,
        FileType::Symlink => FileKind::Symlink,
        _ => FileKind::Other,
    };

    let file_name = posix_path.rsplit('/').next().unwrap_or("");
    let is_dotfile = file_name.starts_with('.') && file_name != "." && file_name != "..";
    let attrs = FileAttributes::from_kind(kind, is_dotfile, options.hide_dotfiles).raw;

    let size = if kind == FileKind::Directory {
        0
    } else {
        meta.len()
    };
    let bs = superblock.block_size.max(512);
    let allocation_size = if size == 0 { 0 } else { size.div_ceil(bs) * bs };

    let last_access_time = timestamp_to_filetime(meta.accessed());
    let last_write_time = timestamp_to_filetime(meta.modified());
    let creation_time = meta
        .created()
        .map(timestamp_to_filetime)
        .unwrap_or(last_write_time);

    FileMetadata {
        canonical_path: posix_path.to_string(),
        kind,
        size,
        allocation_size,
        attributes: attrs,
        mode: meta.mode(),
        uid: meta.uid(),
        gid: meta.gid(),
        creation_time,
        last_access_time,
        last_write_time,
        change_time: last_write_time,
        index_number: stable_index_number(posix_path),
        is_symlink,
    }
}

fn read_file_at_exact_locked(
    ext4: &Ext4,
    canonical_posix_path: &str,
    offset: u64,
    dst: &mut [u8],
) -> Result<usize, Ext4FsError> {
    if dst.is_empty() {
        return Ok(0);
    }
    let p = Ext4Path::try_from(canonical_posix_path)
        .map_err(|_| Ext4FsError::InvalidPath(canonical_posix_path.to_string()))?;

    let mut file = ext4
        .open(p)
        .map_err(|e| map_ext4_err(e, canonical_posix_path))?;

    let file_len = file.metadata().len();
    if offset >= file_len {
        return Ok(0);
    }
    let max_to_read = (file_len - offset).min(dst.len() as u64) as usize;
    if max_to_read == 0 {
        return Ok(0);
    }

    file.seek_to(offset)
        .map_err(|e| map_ext4_err(e, canonical_posix_path))?;

    let mut total = 0usize;
    while total < max_to_read {
        let n = file
            .read_bytes(&mut dst[total..max_to_read])
            .map_err(|e| map_ext4_err(e, canonical_posix_path))?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

/// Normalize Windows (`\a\b\`) or POSIX (`/a/b/`) paths into canonical POSIX form (`/a/b`).
pub fn normalize_input_path(raw: &str) -> Result<String, Ext4FsError> {
    if raw.contains('\0') {
        return Err(Ext4FsError::InvalidPath("path contains NUL byte".into()));
    }
    let replaced = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Ok(String::from("/"))
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

fn join_posix(parent: &str, child: &str) -> String {
    if parent == "/" {
        format!("/{}", child)
    } else {
        format!("{}/{}", parent, child)
    }
}

/// Convert a Unix `Timestamp` to Windows `FILETIME` (100ns ticks since 1601-01-01 UTC).
pub fn timestamp_to_filetime(ts: Timestamp) -> u64 {
    let secs_since_1601 = ts.seconds().saturating_add(EPOCH_DIFF_SECS);
    if secs_since_1601 <= 0 {
        return 0;
    }
    let ticks_secs = (secs_since_1601 as u64).saturating_mul(TICKS_PER_SEC);
    let ticks_nanos = (ts.nanoseconds() / 100) as u64;
    ticks_secs.saturating_add(ticks_nanos)
}

fn stable_index_number(canonical_path: &str) -> u64 {
    if canonical_path == "/" {
        return 2; // Classic ext4 root inode number.
    }
    let mut h = DefaultHasher::new();
    canonical_path.hash(&mut h);
    let v = h.finish();
    if v <= 2 { v + 100 } else { v }
}

fn map_ext4_err(err: Ext4Error, path: &str) -> Ext4FsError {
    match err {
        Ext4Error::NotFound => Ext4FsError::NotFound(path.to_string()),
        Ext4Error::NotADirectory => Ext4FsError::NotADirectory(path.to_string()),
        Ext4Error::IsADirectory => Ext4FsError::IsADirectory(path.to_string()),
        Ext4Error::Incompatible(inc) => Ext4FsError::UnsupportedFeature(inc.to_string()),
        Ext4Error::Corrupt(c) => Ext4FsError::Corrupt(c.to_string()),
        other => Ext4FsError::Corrupt(other.to_string()),
    }
}

fn map_ext4_err_generic(err: Ext4Error) -> Ext4FsError {
    map_ext4_err(err, "/")
}
