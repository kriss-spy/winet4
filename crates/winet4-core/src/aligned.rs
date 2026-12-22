use std::fs::File;
use std::io;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ext4_view::Ext4Read;
use lru::LruCache;

/// Default cache chunk size (64 KiB — a multiple of both 512 and 4096 byte sectors).
pub const DEFAULT_CHUNK_SIZE: u64 = 64 * 1024;
/// Default number of cached chunks (256 * 64 KiB = 16 MiB).
pub const DEFAULT_CACHE_CHUNKS: usize = 256;

/// Thread-safe, strictly read-only random-access block source.
pub trait BlockSource: Send + Sync {
    /// Read bytes starting at `offset` into `buf`.
    /// Callers using [`AlignedBlockReader`] guarantee `offset` and `buf.len()`
    /// are multiples of [`Self::sector_size`] (except possibly at EOF on regular files).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Total readable byte length of this block source.
    fn len(&self) -> u64;

    /// Returns `true` if the block source has zero length.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Logical sector alignment required by the underlying device (512 or 4096).
    fn sector_size(&self) -> u64 {
        512
    }
}

/// Strictly read-only regular-file or raw-file block source.
pub struct FileBlockSource {
    file: File,
    len: u64,
    sector_size: u64,
    #[cfg(windows)]
    io_lock: Mutex<()>,
}

impl FileBlockSource {
    /// Open a file strictly read-only (`GENERIC_READ` on Windows, `O_RDONLY` on Unix).
    pub fn open(path: impl AsRef<Path>, sector_size: u64) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            len,
            sector_size: normalize_sector_size(sector_size),
            #[cfg(windows)]
            io_lock: Mutex::new(()),
        })
    }

    /// Wrap an already-opened read-only `File` with an explicit byte length and sector size.
    pub fn from_file(file: File, len: u64, sector_size: u64) -> Self {
        Self {
            file,
            len,
            sector_size: normalize_sector_size(sector_size),
            #[cfg(windows)]
            io_lock: Mutex::new(()),
        }
    }
}

impl BlockSource for FileBlockSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let max_len = (self.len - offset).min(buf.len() as u64) as usize;
        let slice = &mut buf[..max_len];
        #[cfg(windows)]
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        read_exact_or_eof_file(&self.file, offset, slice)
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u64 {
        self.sector_size
    }
}

#[cfg(unix)]
fn read_exact_or_eof_file(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut total = 0;
    while !buf.is_empty() {
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            break;
        }
        total += n;
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(total)
}

#[cfg(windows)]
fn read_exact_or_eof_file(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    let mut total = 0;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            break;
        }
        total += n;
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(total)
}

/// Strictly bounded read-only sub-range of an underlying [`BlockSource`].
///
/// Used to safely expose a single Linux partition inside a shared physical disk
/// (e.g., `\\.\PhysicalDrive0`) or disk image without ever accessing sibling
/// Windows/EFI partitions.
pub struct SliceBlockSource {
    inner: Arc<dyn BlockSource>,
    base_offset: u64,
    len: u64,
}

impl SliceBlockSource {
    pub fn new(inner: Arc<dyn BlockSource>, base_offset: u64, len: u64) -> io::Result<Self> {
        let end = base_offset.checked_add(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "partition offset + length overflow")
        })?;
        if end > inner.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "partition slice [{}..{}] exceeds device length {}",
                    base_offset,
                    end,
                    inner.len()
                ),
            ));
        }
        Ok(Self {
            inner,
            base_offset,
            len,
        })
    }
}

impl BlockSource for SliceBlockSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let max_len = (self.len - offset).min(buf.len() as u64) as usize;
        let abs_offset = self.base_offset.checked_add(offset).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "slice read offset overflow")
        })?;
        self.inner.read_at(abs_offset, &mut buf[..max_len])
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u64 {
        self.inner.sector_size()
    }
}

/// In-memory block source (useful for tests and synthetic fixtures).
pub struct MemoryBlockSource {
    data: Vec<u8>,
    sector_size: u64,
    strict_alignment: bool,
}

impl MemoryBlockSource {
    pub fn new(data: Vec<u8>, sector_size: u64, strict_alignment: bool) -> Self {
        Self {
            data,
            sector_size: normalize_sector_size(sector_size),
            strict_alignment,
        }
    }
}

impl BlockSource for MemoryBlockSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.strict_alignment {
            if offset % self.sector_size != 0 || (buf.len() as u64) % self.sector_size != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "unaligned raw device read: offset={}, len={}, sector_size={}",
                        offset,
                        buf.len(),
                        self.sector_size
                    ),
                ));
            }
        }
        if offset >= self.data.len() as u64 || buf.is_empty() {
            return Ok(0);
        }
        let start = offset as usize;
        let available = self.data.len() - start;
        let to_copy = available.min(buf.len());
        buf[..to_copy].copy_from_slice(&self.data[start..start + to_copy]);
        Ok(to_copy)
    }

    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn sector_size(&self) -> u64 {
        self.sector_size
    }
}

/// Sector-aligned + LRU-cached reader implementing [`ext4_view::Ext4Read`].
///
/// Guarantees that every call to the underlying [`BlockSource::read_at`] is aligned
/// to `sector_size` (512B or 4096B) on both offset and buffer length, preventing
/// `ERROR_INVALID_PARAMETER` on Windows raw disk/partition handles (including 4Kn disks).
#[derive(Clone)]
pub struct AlignedBlockReader {
    source: Arc<dyn BlockSource>,
    sector_size: u64,
    chunk_size: u64,
    cache: Arc<Mutex<LruCache<u64, Arc<[u8]>>>>,
}

impl AlignedBlockReader {
    pub fn new(source: Arc<dyn BlockSource>) -> Self {
        Self::with_config(source, DEFAULT_CHUNK_SIZE, DEFAULT_CACHE_CHUNKS)
    }

    pub fn with_config(
        source: Arc<dyn BlockSource>,
        requested_chunk_size: u64,
        cache_chunks: usize,
    ) -> Self {
        let sector_size = normalize_sector_size(source.sector_size());
        // Ensure chunk_size is a non-zero multiple of sector_size.
        let chunk_size = requested_chunk_size
            .max(sector_size)
            .div_ceil(sector_size)
            * sector_size;
        let cap = NonZeroUsize::new(cache_chunks.max(1)).unwrap();
        Self {
            source,
            sector_size,
            chunk_size,
            cache: Arc::new(Mutex::new(LruCache::new(cap))),
        }
    }

    pub fn len(&self) -> u64 {
        self.source.len()
    }

    pub fn is_empty(&self) -> bool {
        self.source.is_empty()
    }

    pub fn sector_size(&self) -> u64 {
        self.sector_size
    }

    /// Read exact bytes at any arbitrary byte offset and length.
    pub fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = offset.checked_add(dst.len() as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "read offset + length overflow")
        })?;
        if end > self.source.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "read [{}..{}] exceeds volume size {}",
                    offset,
                    end,
                    self.source.len()
                ),
            ));
        }

        // For large direct reads (>= 2 chunks), bypass the LRU cache to avoid
        // thrashing metadata blocks while still maintaining strict sector alignment.
        if dst.len() as u64 >= self.chunk_size * 2 {
            return self.read_aligned_uncached(offset, dst);
        }

        let mut cur_off = offset;
        let mut written = 0usize;
        while written < dst.len() {
            let chunk_idx = cur_off / self.chunk_size;
            let chunk_off = (cur_off % self.chunk_size) as usize;
            let chunk = self.get_chunk(chunk_idx)?;
            if chunk_off >= chunk.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF inside cached chunk",
                ));
            }
            let take = (dst.len() - written).min(chunk.len() - chunk_off);
            dst[written..written + take].copy_from_slice(&chunk[chunk_off..chunk_off + take]);
            written += take;
            cur_off += take as u64;
        }
        Ok(())
    }

    fn get_chunk(&self, chunk_idx: u64) -> io::Result<Arc<[u8]>> {
        {
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&chunk_idx) {
                return Ok(Arc::clone(hit));
            }
        }

        let chunk_start = chunk_idx
            .checked_mul(self.chunk_size)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "chunk index overflow"))?;
        let remaining = self.source.len().saturating_sub(chunk_start);
        if remaining == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "chunk past EOF"));
        }

        // Round read length up to a multiple of sector_size (clamped only if device itself is unaligned).
        let desired = remaining.min(self.chunk_size);
        let aligned_len = desired.div_ceil(self.sector_size) * self.sector_size;
        let mut buf = vec![0u8; aligned_len as usize];
        let n = self.source.read_at(chunk_start, &mut buf)?;
        if (n as u64) < desired {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("short read at offset {}: got {} of {}", chunk_start, n, desired),
            ));
        }
        buf.truncate(desired as usize);
        let arc: Arc<[u8]> = Arc::from(buf.into_boxed_slice());

        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.put(chunk_idx, Arc::clone(&arc));
        Ok(arc)
    }

    fn read_aligned_uncached(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        let aligned_start = (offset / self.sector_size) * self.sector_size;
        let head_skip = (offset - aligned_start) as usize;
        let total_needed = head_skip + dst.len();
        let aligned_len =
            ((total_needed as u64).div_ceil(self.sector_size) * self.sector_size) as usize;

        // Read in bounded 1 MiB aligned windows so huge reads don't allocate excessive scratch RAM.
        let window_size = ((1024 * 1024u64).div_ceil(self.sector_size) * self.sector_size) as usize;
        let mut scratch = vec![0u8; aligned_len.min(window_size)];

        let mut cur_aligned = aligned_start;
        let mut skip = head_skip;
        let mut dst_pos = 0usize;

        while dst_pos < dst.len() {
            let rem_aligned = aligned_len - (cur_aligned - aligned_start) as usize;
            let this_read = rem_aligned.min(scratch.len());
            let n = self.source.read_at(cur_aligned, &mut scratch[..this_read])?;
            let valid_after_skip = n.saturating_sub(skip);
            let need = dst.len() - dst_pos;
            let copy_len = valid_after_skip.min(need);
            if copy_len == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("short uncached read at offset {}", cur_aligned),
                ));
            }
            dst[dst_pos..dst_pos + copy_len].copy_from_slice(&scratch[skip..skip + copy_len]);
            dst_pos += copy_len;
            cur_aligned += this_read as u64;
            skip = 0;
        }
        Ok(())
    }
}

impl Ext4Read for AlignedBlockReader {
    fn read(
        &mut self,
        start_byte: u64,
        dst: &mut [u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        self.read_exact_at(start_byte, dst)
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync + 'static>)
    }
}

fn normalize_sector_size(sector_size: u64) -> u64 {
    if sector_size >= 512 && sector_size.is_power_of_two() && sector_size <= 65536 {
        sector_size
    } else {
        512
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_4kn_alignment_on_unaligned_reads() {
        let mut raw = vec![0u8; 4096 * 64];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let src = Arc::new(MemoryBlockSource::new(raw.clone(), 4096, true));
        let reader = AlignedBlockReader::with_config(src, 4096, 8);

        // Unaligned small read crossing sector boundary.
        let mut out = vec![0u8; 137];
        reader.read_exact_at(4000, &mut out).unwrap();
        assert_eq!(out, raw[4000..4137]);

        // Unaligned large read bypassing cache.
        let mut big = vec![0u8; 4096 * 5 + 333];
        reader.read_exact_at(123, &mut big).unwrap();
        assert_eq!(big, raw[123..123 + big.len()]);
    }
}
