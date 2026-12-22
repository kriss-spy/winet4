use std::io;
use std::sync::Arc;

use crc32fast::Hasher;

use crate::aligned::{AlignedBlockReader, BlockSource, SliceBlockSource};
use crate::superblock::Ext4SuperblockInfo;

/// Standard GPT Partition Type GUID for Linux filesystem data (`0FC63DAF-8483-4772-8E79-3D69D8477DE4`).
pub const GPT_LINUX_FILESYSTEM_GUID: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
/// GPT Partition Type GUID for Linux `/home` (`933AC7E1-2EB4-4F13-B844-0E14E2AEF915`).
pub const GPT_LINUX_HOME_GUID: &str = "933ac7e1-2eb4-4f13-b844-0e14e2aef915";
/// GPT Partition Type GUID for Linux root x86-64 (`4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709`).
pub const GPT_LINUX_ROOT_X64_GUID: &str = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionScheme {
    Gpt,
    Mbr,
    WholeDisk,
}

#[derive(Debug, Clone)]
pub struct PartitionInfo {
    /// 1-based partition number matching Windows `\Device\HarddiskN\PartitionM` ordering
    /// (0 if [`PartitionScheme::WholeDisk`]).
    pub partition_number: u32,
    pub scheme: PartitionScheme,
    /// Byte offset of partition start relative to the disk.
    pub start_offset: u64,
    /// Partition size in bytes.
    pub size_bytes: u64,
    /// GPT type GUID or MBR type hex string (e.g., `"0x83"`).
    pub type_id: String,
    /// GPT partition name (empty for MBR/WholeDisk).
    pub name: String,
    /// Populated if an ext2/ext3/ext4 superblock was detected at offset 1024 of this partition.
    pub ext4: Option<Ext4SuperblockInfo>,
}

/// Scan a disk (or disk image) for GPT/MBR partitions and probe each for ext2/ext3/ext4.
///
/// Works identically for shared dual-boot disks containing Windows EFI/MSR/NTFS partitions
/// alongside Linux ext4 partitions, as well as standalone ext4 image files.
pub fn scan_partitions(source: Arc<dyn BlockSource>) -> io::Result<Vec<PartitionInfo>> {
    let reader = AlignedBlockReader::new(Arc::clone(&source));
    let sector = reader.sector_size();

    // 1. Try GPT (checking both logical sector size and 512B fallback for image files).
    for gpt_sector in candidate_sector_sizes(sector) {
        if let Some(mut parts) = parse_gpt(&reader, gpt_sector)? {
            for p in &mut parts {
                p.ext4 = probe_slice(&source, p.start_offset, p.size_bytes)?;
            }
            return Ok(parts);
        }
    }

    // 2. Try MBR (classic DOS partition table).
    if let Some(mut parts) = parse_mbr(&reader, sector)? {
        for p in &mut parts {
            p.ext4 = probe_slice(&source, p.start_offset, p.size_bytes)?;
        }
        return Ok(parts);
    }

    // 3. Fall back to checking if the entire device/file is a bare ext2/ext3/ext4 image.
    if let Some(sb) = Ext4SuperblockInfo::probe(&reader)? {
        return Ok(vec![PartitionInfo {
            partition_number: 0,
            scheme: PartitionScheme::WholeDisk,
            start_offset: 0,
            size_bytes: source.len(),
            type_id: "raw-ext".to_string(),
            name: String::new(),
            ext4: Some(sb),
        }]);
    }

    Ok(Vec::new())
}

fn candidate_sector_sizes(device_sector: u64) -> Vec<u64> {
    if device_sector == 4096 {
        vec![4096, 512]
    } else {
        vec![device_sector, 4096]
    }
}

fn probe_slice(
    source: &Arc<dyn BlockSource>,
    start: u64,
    len: u64,
) -> io::Result<Option<Ext4SuperblockInfo>> {
    if len < 2048 || start.saturating_add(len) > source.len() {
        return Ok(None);
    }
    let slice = Arc::new(SliceBlockSource::new(Arc::clone(source), start, len)?);
    let reader = AlignedBlockReader::with_config(slice, 4096, 4);
    Ext4SuperblockInfo::probe(&reader)
}

fn parse_gpt(reader: &AlignedBlockReader, lba_size: u64) -> io::Result<Option<Vec<PartitionInfo>>> {
    if reader.len() < lba_size * 3 {
        return Ok(None);
    }
    let mut hdr = vec![0u8; lba_size as usize];
    reader.read_exact_at(lba_size, &mut hdr)?;
    if &hdr[0..8] != b"EFI PART" {
        return Ok(None);
    }

    let hdr_size = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
    if hdr_size < 92 || hdr_size > hdr.len() {
        return Ok(None);
    }

    // Verify GPT header CRC32.
    let expected_hdr_crc = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
    let mut hdr_copy = hdr[..hdr_size].to_vec();
    hdr_copy[16..20].fill(0);
    if crc32(&hdr_copy) != expected_hdr_crc {
        return Ok(None);
    }

    let part_entry_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let num_entries = u32::from_le_bytes(hdr[80..84].try_into().unwrap());
    let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    let expected_array_crc = u32::from_le_bytes(hdr[88..92].try_into().unwrap());

    if entry_size < 128 || entry_size > 4096 || num_entries == 0 || num_entries > 4096 {
        return Ok(None);
    }

    let array_offset = match part_entry_lba.checked_mul(lba_size) {
        Some(v) => v,
        None => return Ok(None),
    };
    let array_bytes = match (num_entries as usize).checked_mul(entry_size) {
        Some(v) => v,
        None => return Ok(None),
    };
    if array_offset.saturating_add(array_bytes as u64) > reader.len() {
        return Ok(None);
    }

    let mut table = vec![0u8; array_bytes];
    reader.read_exact_at(array_offset, &mut table)?;
    if crc32(&table) != expected_array_crc {
        return Ok(None);
    }

    let mut parts = Vec::new();
    let mut win_part_num = 0u32;
    for i in 0..(num_entries as usize) {
        let e = &table[i * entry_size..(i + 1) * entry_size];
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        win_part_num += 1;
        let first_lba = u64::from_le_bytes(e[32..40].try_into().unwrap());
        let last_lba = u64::from_le_bytes(e[40..48].try_into().unwrap());
        if last_lba < first_lba {
            continue;
        }
        let start_offset = match first_lba.checked_mul(lba_size) {
            Some(v) => v,
            None => continue,
        };
        let size_bytes = match last_lba
            .checked_sub(first_lba)
            .and_then(|d| d.checked_add(1))
            .and_then(|s| s.checked_mul(lba_size))
        {
            Some(v) => v,
            None => continue,
        };

        let type_id = format_gpt_guid(&e[0..16]);
        let name = decode_utf16le_z(&e[56..128]);

        parts.push(PartitionInfo {
            partition_number: win_part_num,
            scheme: PartitionScheme::Gpt,
            start_offset,
            size_bytes,
            type_id,
            name,
            ext4: None,
        });
    }
    Ok(Some(parts))
}

fn parse_mbr(reader: &AlignedBlockReader, lba_size: u64) -> io::Result<Option<Vec<PartitionInfo>>> {
    if reader.len() < 512 {
        return Ok(None);
    }
    let mut mbr = [0u8; 512];
    reader.read_exact_at(0, &mut mbr)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Ok(None);
    }

    // If any primary entry has type 0xEE (GPT protective MBR), do not treat as legacy MBR.
    for slot in 0..4 {
        let base = 446 + slot * 16;
        if mbr[base + 4] == 0xEE {
            return Ok(None);
        }
    }

    let mut parts = Vec::new();
    let mut part_num = 0u32;
    let mut extended_lba: Option<u64> = None;

    for slot in 0..4 {
        let base = 446 + slot * 16;
        let ptype = mbr[base + 4];
        let start_lba = u32::from_le_bytes(mbr[base + 8..base + 12].try_into().unwrap()) as u64;
        let sectors = u32::from_le_bytes(mbr[base + 12..base + 16].try_into().unwrap()) as u64;
        if ptype == 0 || sectors == 0 {
            continue;
        }
        if matches!(ptype, 0x05 | 0x0F | 0x85) {
            extended_lba = Some(start_lba);
            continue;
        }
        part_num += 1;
        parts.push(PartitionInfo {
            partition_number: part_num,
            scheme: PartitionScheme::Mbr,
            start_offset: start_lba.saturating_mul(lba_size),
            size_bytes: sectors.saturating_mul(lba_size),
            type_id: format!("0x{:02x}", ptype),
            name: String::new(),
            ext4: None,
        });
    }

    // Walk EBR chain for logical partitions if an extended partition exists.
    if let Some(ext_base) = extended_lba {
        let mut cur_ebr = ext_base;
        for _ in 0..64 {
            let ebr_off = cur_ebr.saturating_mul(lba_size);
            if ebr_off.saturating_add(512) > reader.len() {
                break;
            }
            let mut ebr = [0u8; 512];
            reader.read_exact_at(ebr_off, &mut ebr)?;
            if ebr[510] != 0x55 || ebr[511] != 0xAA {
                break;
            }
            let ptype = ebr[446 + 4];
            let rel_start = u32::from_le_bytes(ebr[446 + 8..446 + 12].try_into().unwrap()) as u64;
            let sectors = u32::from_le_bytes(ebr[446 + 12..446 + 16].try_into().unwrap()) as u64;
            if ptype != 0 && sectors != 0 {
                part_num += 1;
                parts.push(PartitionInfo {
                    partition_number: part_num,
                    scheme: PartitionScheme::Mbr,
                    start_offset: cur_ebr.saturating_add(rel_start).saturating_mul(lba_size),
                    size_bytes: sectors.saturating_mul(lba_size),
                    type_id: format!("0x{:02x}", ptype),
                    name: String::new(),
                    ext4: None,
                });
            }
            let next_type = ebr[462 + 4];
            let next_rel = u32::from_le_bytes(ebr[462 + 8..462 + 12].try_into().unwrap()) as u64;
            if next_type == 0 || next_rel == 0 {
                break;
            }
            cur_ebr = ext_base.saturating_add(next_rel);
        }
    }

    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts))
}

fn crc32(data: &[u8]) -> u32 {
    let mut h = Hasher::new();
    h.update(data);
    h.finalize()
}

fn format_gpt_guid(g: &[u8]) -> String {
    let d1 = u32::from_le_bytes(g[0..4].try_into().unwrap());
    let d2 = u16::from_le_bytes(g[4..6].try_into().unwrap());
    let d3 = u16::from_le_bytes(g[6..8].try_into().unwrap());
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        d1, d2, d3, g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    )
}

fn decode_utf16le_z(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}
