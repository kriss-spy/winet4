#![cfg(windows)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, GENERIC_READ, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use winet4_core::{
    scan_partitions, BlockSource, Ext4SuperblockInfo, FileBlockSource, PartitionInfo,
    SliceBlockSource,
};

#[repr(C)]
struct GetLengthInformation {
    length: i64,
}

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional_parameters: [u8; 1],
}

#[repr(C)]
struct StorageAccessAlignmentDescriptor {
    version: u32,
    size: u32,
    bytes_per_cache_line: u32,
    bytes_offset_for_cache_alignment: u32,
    bytes_per_logical_sector: u32,
    bytes_per_physical_sector: u32,
    bytes_offset_for_sector_alignment: u32,
}

#[repr(C)]
struct DiskGeometry {
    cylinders: i64,
    media_type: u32,
    tracks_per_cylinder: u32,
    sectors_per_track: u32,
    bytes_per_sector: u32,
}

#[repr(C)]
struct DiskGeometryEx {
    geometry: DiskGeometry,
    disk_size: i64,
    data: [u8; 1],
}

#[derive(Debug, Clone)]
pub struct DiscoveredExt4Partition {
    pub disk_number: u32,
    pub partition_number: u32,
    pub device_path: String,
    pub short_id: String,
    pub start_offset: u64,
    pub size_bytes: u64,
    #[allow(dead_code)]
    pub sector_size: u64,
    #[allow(dead_code)]
    pub gpt_name: String,
    pub superblock: Ext4SuperblockInfo,
}

fn to_wide_z(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Open a Windows raw disk or partition handle strictly READ-ONLY (`GENERIC_READ`).
fn open_raw_readonly(path: &str) -> io::Result<File> {
    let wide = to_wide_z(path);
    let handle: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

fn query_device_length(file: &File) -> io::Result<u64> {
    let mut info = GetLengthInformation { length: 0 };
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            IOCTL_DISK_GET_LENGTH_INFO,
            std::ptr::null(),
            0,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<GetLengthInformation>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || info.length <= 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.length as u64)
}

fn query_sector_size(file: &File) -> u64 {
    // Try StorageAccessAlignmentProperty (PropertyId = 6, StandardQuery = 0).
    let query = StoragePropertyQuery {
        property_id: 6,
        query_type: 0,
        additional_parameters: [0],
    };
    let mut desc = StorageAccessAlignmentDescriptor {
        version: 0,
        size: 0,
        bytes_per_cache_line: 0,
        bytes_offset_for_cache_alignment: 0,
        bytes_per_logical_sector: 0,
        bytes_per_physical_sector: 0,
        bytes_offset_for_sector_alignment: 0,
    };
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const _,
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            &mut desc as *mut _ as *mut _,
            std::mem::size_of::<StorageAccessAlignmentDescriptor>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok != 0
        && desc.bytes_per_logical_sector >= 512
        && desc.bytes_per_logical_sector.is_power_of_two()
    {
        return desc.bytes_per_logical_sector as u64;
    }

    // Fallback to IOCTL_DISK_GET_DRIVE_GEOMETRY_EX.
    let mut geom = DiskGeometryEx {
        geometry: DiskGeometry {
            cylinders: 0,
            media_type: 0,
            tracks_per_cylinder: 0,
            sectors_per_track: 0,
            bytes_per_sector: 0,
        },
        disk_size: 0,
        data: [0],
    };
    let ok2 = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            std::ptr::null(),
            0,
            &mut geom as *mut _ as *mut _,
            std::mem::size_of::<DiskGeometryEx>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok2 != 0
        && geom.geometry.bytes_per_sector >= 512
        && geom.geometry.bytes_per_sector.is_power_of_two()
    {
        return geom.geometry.bytes_per_sector as u64;
    }

    512
}

fn open_physical_drive_source(disk_num: u32) -> io::Result<Arc<dyn BlockSource>> {
    let path = format!(r"\\.\PhysicalDrive{}", disk_num);
    let file = open_raw_readonly(&path)?;
    let len = query_device_length(&file)?;
    let sector_size = query_sector_size(&file);
    Ok(Arc::new(FileBlockSource::from_file(file, len, sector_size)))
}

/// Scan all attached physical disks (`PhysicalDrive0..32`, including the running Windows OS disk!)
/// for ext2/ext3/ext4 partitions.
pub fn discover_ext4_partitions() -> Result<Vec<DiscoveredExt4Partition>> {
    let mut found = Vec::new();
    let mut saw_access_denied = false;

    for disk_num in 0..32u32 {
        let src = match open_physical_drive_source(disk_num) {
            Ok(s) => s,
            Err(e) => {
                let code = e.raw_os_error().unwrap_or(0) as u32;
                if code == ERROR_ACCESS_DENIED {
                    saw_access_denied = true;
                }
                if code == ERROR_FILE_NOT_FOUND {
                    continue;
                }
                continue;
            }
        };

        let sector_size = src.sector_size();
        let parts: Vec<PartitionInfo> = match scan_partitions(src) {
            Ok(p) => p,
            Err(_) => continue,
        };

        for p in parts {
            if let Some(sb) = p.ext4 {
                let device_path = if p.partition_number > 0 {
                    format!(
                        r"\\?\GLOBALROOT\Device\Harddisk{}\Partition{}",
                        disk_num, p.partition_number
                    )
                } else {
                    format!(r"\\.\PhysicalDrive{}", disk_num)
                };
                let short_id = if p.partition_number > 0 {
                    format!("disk{}p{}", disk_num, p.partition_number)
                } else {
                    format!("disk{}", disk_num)
                };
                found.push(DiscoveredExt4Partition {
                    disk_number: disk_num,
                    partition_number: p.partition_number,
                    device_path,
                    short_id,
                    start_offset: p.start_offset,
                    size_bytes: p.size_bytes,
                    sector_size,
                    gpt_name: p.name,
                    superblock: sb,
                });
            }
        }
    }

    if found.is_empty() && saw_access_denied {
        bail!("Access denied opening physical disks. Run as Administrator (or via WinFsp.Launcher service).");
    }

    Ok(found)
}

/// Open a Windows partition or raw device path strictly read-only.
///
/// Supports:
/// - `auto` (first discovered ext4 partition across all physical disks)
/// - `disk<N>p<M>` or `disk<N>:<M>` (e.g. `disk0p4` for a partition on the Windows OS disk)
/// - `UUID=<uuid>` or `LABEL=<label>`
/// - `\\?\GLOBALROOT\Device\HarddiskN\PartitionM` or `\\.\HarddiskNPartitionM`
pub fn open_windows_target(spec: &str) -> Result<(Arc<dyn BlockSource>, String)> {
    let trimmed = spec.trim();

    // 1. Friendly selectors backed by physical disk scan.
    if trimmed.eq_ignore_ascii_case("auto") {
        let all = discover_ext4_partitions()?;
        let first = all
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("No ext2/ext3/ext4 partitions found on any physical disk"))?;
        return open_discovered_partition(&first);
    }

    if let Some(uuid_req) = strip_prefix_ci(trimmed, "UUID=") {
        let all = discover_ext4_partitions()?;
        let matched = all
            .into_iter()
            .find(|p| p.superblock.uuid.eq_ignore_ascii_case(uuid_req))
            .ok_or_else(|| anyhow!("No ext4 partition found with UUID={}", uuid_req))?;
        return open_discovered_partition(&matched);
    }

    if let Some(label_req) = strip_prefix_ci(trimmed, "LABEL=") {
        let all = discover_ext4_partitions()?;
        let matched = all
            .into_iter()
            .find(|p| p.superblock.label.eq_ignore_ascii_case(label_req))
            .ok_or_else(|| anyhow!("No ext4 partition found with LABEL={}", label_req))?;
        return open_discovered_partition(&matched);
    }

    if let Some((disk_num, part_num)) = parse_disk_part_shorthand(trimmed) {
        return open_disk_partition(disk_num, part_num);
    }

    // 2. Direct Windows device path (e.g. \\?\GLOBALROOT\Device\Harddisk0\Partition4).
    if trimmed.starts_with(r"\\?\") || trimmed.starts_with(r"\\.\") {
        let file = open_raw_readonly(trimmed)
            .with_context(|| format!("Failed to open raw Windows device '{}'", trimmed))?;
        let len = query_device_length(&file)
            .with_context(|| format!("Failed to query length of '{}'", trimmed))?;
        let sector = query_sector_size(&file);
        let src: Arc<dyn BlockSource> = Arc::new(FileBlockSource::from_file(file, len, sector));
        return Ok((src, trimmed.to_string()));
    }

    bail!("Not a Windows physical disk selector: {}", spec)
}

fn open_discovered_partition(p: &DiscoveredExt4Partition) -> Result<(Arc<dyn BlockSource>, String)> {
    // Try direct partition handle first; if Windows did not expose a device object for this
    // hidden Linux partition, fall back cleanly to a bounded read-only slice on PhysicalDriveN.
    if p.partition_number > 0 {
        if let Ok(file) = open_raw_readonly(&p.device_path) {
            if let Ok(len) = query_device_length(&file) {
                let sector = query_sector_size(&file);
                return Ok((
                    Arc::new(FileBlockSource::from_file(file, len, sector)),
                    format!("{} ({})", p.short_id, p.device_path),
                ));
            }
        }
    }

    let disk_src = open_physical_drive_source(p.disk_number)
        .with_context(|| format!("Failed to open PhysicalDrive{}", p.disk_number))?;
    let slice = SliceBlockSource::new(disk_src, p.start_offset, p.size_bytes)?;
    Ok((
        Arc::new(slice),
        format!(
            "{} (slice on PhysicalDrive{} @ {}..+{})",
            p.short_id, p.disk_number, p.start_offset, p.size_bytes
        ),
    ))
}

fn open_disk_partition(disk_num: u32, part_num: u32) -> Result<(Arc<dyn BlockSource>, String)> {
    let dev_path = format!(
        r"\\?\GLOBALROOT\Device\Harddisk{}\Partition{}",
        disk_num, part_num
    );
    if let Ok(file) = open_raw_readonly(&dev_path) {
        if let Ok(len) = query_device_length(&file) {
            let sector = query_sector_size(&file);
            return Ok((
                Arc::new(FileBlockSource::from_file(file, len, sector)),
                format!("disk{}p{} ({})", disk_num, part_num, dev_path),
            ));
        }
    }

    // Fallback: parse GPT/MBR on PhysicalDriveN and slice strictly to Partition M.
    let disk_src = open_physical_drive_source(disk_num)
        .with_context(|| format!("Failed to open PhysicalDrive{}", disk_num))?;
    let parts = scan_partitions(Arc::clone(&disk_src))?;
    let target = parts
        .into_iter()
        .find(|p| p.partition_number == part_num)
        .ok_or_else(|| {
            anyhow!(
                "Partition {} not found on PhysicalDrive{}",
                part_num,
                disk_num
            )
        })?;
    let slice = SliceBlockSource::new(disk_src, target.start_offset, target.size_bytes)?;
    Ok((
        Arc::new(slice),
        format!("disk{}p{} (PhysicalDrive{} slice)", disk_num, part_num, disk_num),
    ))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_disk_part_shorthand(s: &str) -> Option<(u32, u32)> {
    let rest = strip_prefix_ci(s, "disk")?;
    let (d_str, p_str) = rest
        .split_once('p')
        .or_else(|| rest.split_once('P'))
        .or_else(|| rest.split_once(':'))?;
    let d: u32 = d_str.parse().ok()?;
    let p: u32 = p_str.parse().ok()?;
    if p == 0 {
        return None;
    }
    Some((d, p))
}

#[allow(dead_code)]
fn _keep_close_handle_import() {
    let _ = CloseHandle;
}
