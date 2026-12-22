use std::io;

use crate::aligned::AlignedBlockReader;

/// Byte offset of the primary ext2/ext3/ext4 superblock within a partition.
pub const EXT_SUPERBLOCK_OFFSET: u64 = 1024;
/// Size of the ext2/ext3/ext4 superblock structure.
pub const EXT_SUPERBLOCK_SIZE: usize = 1024;
/// Little-endian magic number at superblock offset `0x38`.
pub const EXT_SUPERBLOCK_MAGIC: u16 = 0xEF53;

// Compatible feature flags
pub const COMPAT_HAS_JOURNAL: u32 = 0x0004;

// Incompatible feature flags
pub const INCOMPAT_COMPRESSION: u32 = 0x0001;
pub const INCOMPAT_FILETYPE: u32 = 0x0002;
pub const INCOMPAT_RECOVER: u32 = 0x0004;
pub const INCOMPAT_JOURNAL_DEV: u32 = 0x0008;
pub const INCOMPAT_META_BG: u32 = 0x0010;
pub const INCOMPAT_EXTENTS: u32 = 0x0040;
pub const INCOMPAT_64BIT: u32 = 0x0080;
pub const INCOMPAT_MMP: u32 = 0x0100;
pub const INCOMPAT_FLEX_BG: u32 = 0x0200;
pub const INCOMPAT_EA_INODE: u32 = 0x0400;
pub const INCOMPAT_DIRDATA: u32 = 0x1000;
pub const INCOMPAT_CSUM_SEED: u32 = 0x2000;
pub const INCOMPAT_LARGEDIR: u32 = 0x4000;
pub const INCOMPAT_INLINE_DATA: u32 = 0x8000;
pub const INCOMPAT_ENCRYPT: u32 = 0x10000;
pub const INCOMPAT_CASEFOLD: u32 = 0x20000;

// Read-only compatible feature flags
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
pub const RO_COMPAT_ORPHAN_FILE: u32 = 0x1000;

/// Parsed summary of an ext2/ext3/ext4 superblock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ext4SuperblockInfo {
    pub fs_type: &'static str,
    pub block_size: u64,
    pub blocks_count: u64,
    pub free_blocks_count: u64,
    pub inodes_count: u32,
    pub free_inodes_count: u32,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub uuid: String,
    pub label: String,
    pub feature_compat: u32,
    pub feature_incompat: u32,
    pub feature_ro_compat: u32,
    pub needs_journal_recovery: bool,
}

impl Ext4SuperblockInfo {
    /// Probe a block reader for a valid ext2/ext3/ext4 superblock at offset 1024.
    pub fn probe(reader: &AlignedBlockReader) -> io::Result<Option<Self>> {
        if reader.len() < EXT_SUPERBLOCK_OFFSET + EXT_SUPERBLOCK_SIZE as u64 {
            return Ok(None);
        }
        let mut sb = [0u8; EXT_SUPERBLOCK_SIZE];
        reader.read_exact_at(EXT_SUPERBLOCK_OFFSET, &mut sb)?;
        Ok(Self::parse(&sb))
    }

    /// Parse a raw 1024-byte ext superblock buffer.
    pub fn parse(sb: &[u8]) -> Option<Self> {
        if sb.len() < EXT_SUPERBLOCK_SIZE {
            return None;
        }
        let magic = le_u16(sb, 0x38);
        if magic != EXT_SUPERBLOCK_MAGIC {
            return None;
        }

        let log_block_size = le_u32(sb, 0x18);
        if log_block_size > 6 {
            return None;
        }
        let block_size = 1024u64 << log_block_size;

        let inodes_count = le_u32(sb, 0x00);
        let blocks_lo = le_u32(sb, 0x04) as u64;
        let free_blocks_lo = le_u32(sb, 0x0C) as u64;
        let free_inodes_count = le_u32(sb, 0x10);

        let feature_compat = le_u32(sb, 0x5C);
        let feature_incompat = le_u32(sb, 0x60);
        let feature_ro_compat = le_u32(sb, 0x64);

        // Reject external journal devices (not mountable filesystems).
        if (feature_incompat & INCOMPAT_JOURNAL_DEV) != 0 {
            return None;
        }

        let is_64bit = (feature_incompat & INCOMPAT_64BIT) != 0;
        let blocks_hi = if is_64bit { le_u32(sb, 0x150) as u64 } else { 0 };
        let free_blocks_hi = if is_64bit { le_u32(sb, 0x158) as u64 } else { 0 };

        let blocks_count = blocks_lo | (blocks_hi << 32);
        let free_blocks_count = (free_blocks_lo | (free_blocks_hi << 32)).min(blocks_count);
        if blocks_count == 0 || inodes_count == 0 {
            return None;
        }

        let total_bytes = blocks_count.saturating_mul(block_size);
        let free_bytes = free_blocks_count.saturating_mul(block_size);

        let uuid_bytes = &sb[0x68..0x78];
        let uuid = format_uuid(uuid_bytes);

        let label_raw = &sb[0x78..0x88];
        let label_end = label_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(label_raw.len());
        let label = String::from_utf8_lossy(&label_raw[..label_end])
            .trim()
            .to_string();

        let has_ext4 = (feature_incompat
            & (INCOMPAT_EXTENTS | INCOMPAT_64BIT | INCOMPAT_FLEX_BG | INCOMPAT_META_BG))
            != 0
            || (feature_ro_compat & RO_COMPAT_METADATA_CSUM) != 0;
        let has_journal = (feature_compat & COMPAT_HAS_JOURNAL) != 0;
        let fs_type = if has_ext4 {
            "ext4"
        } else if has_journal {
            "ext3"
        } else {
            "ext2"
        };

        let needs_journal_recovery = (feature_incompat & INCOMPAT_RECOVER) != 0;

        Some(Self {
            fs_type,
            block_size,
            blocks_count,
            free_blocks_count,
            inodes_count,
            free_inodes_count,
            total_bytes,
            free_bytes,
            uuid,
            label,
            feature_compat,
            feature_incompat,
            feature_ro_compat,
            needs_journal_recovery,
        })
    }

    /// Return human-readable names of any incompatible features that cannot be read.
    pub fn unsupported_incompat_features(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if (self.feature_incompat & INCOMPAT_ENCRYPT) != 0 {
            out.push("encrypt (fscrypt)");
        }
        if (self.feature_incompat & INCOMPAT_INLINE_DATA) != 0 {
            out.push("inline_data");
        }
        if (self.feature_incompat & INCOMPAT_CASEFOLD) != 0 {
            out.push("casefold");
        }
        if (self.feature_incompat & INCOMPAT_COMPRESSION) != 0 {
            out.push("compression");
        }
        out
    }

    /// Human-readable summary of notable features present on this volume.
    pub fn feature_names(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        if (self.feature_compat & COMPAT_HAS_JOURNAL) != 0 {
            f.push("has_journal");
        }
        if (self.feature_incompat & INCOMPAT_EXTENTS) != 0 {
            f.push("extents");
        }
        if (self.feature_incompat & INCOMPAT_64BIT) != 0 {
            f.push("64bit");
        }
        if (self.feature_incompat & INCOMPAT_FLEX_BG) != 0 {
            f.push("flex_bg");
        }
        if (self.feature_incompat & INCOMPAT_RECOVER) != 0 {
            f.push("needs_recovery");
        }
        if (self.feature_incompat & INCOMPAT_CSUM_SEED) != 0 {
            f.push("csum_seed");
        }
        if (self.feature_incompat & INCOMPAT_INLINE_DATA) != 0 {
            f.push("inline_data");
        }
        if (self.feature_incompat & INCOMPAT_ENCRYPT) != 0 {
            f.push("encrypt");
        }
        if (self.feature_incompat & INCOMPAT_CASEFOLD) != 0 {
            f.push("casefold");
        }
        if (self.feature_ro_compat & RO_COMPAT_METADATA_CSUM) != 0 {
            f.push("metadata_csum");
        }
        if (self.feature_ro_compat & RO_COMPAT_ORPHAN_FILE) != 0 {
            f.push("orphan_file");
        }
        f
    }
}

fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn format_uuid(b: &[u8]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15],
    )
}
