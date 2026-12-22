#![cfg(windows)]

use std::ffi::{c_int, c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};

use winet4_core::{Ext4FsError, Ext4Volume, FileKind, FileMetadata};

// Standard NTSTATUS codes returned to WinFsp.
const STATUS_SUCCESS: i32 = 0x0000_0000u32 as i32;
const STATUS_END_OF_FILE: i32 = 0xC000_0011u32 as i32;
const STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003Au32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BAu32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103u32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2u32 as i32;
const STATUS_UNEXPECTED_IO_ERROR: i32 = 0xC000_00E9u32 as i32;

const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Winet4FileInfo {
    file_attributes: u32,
    reparse_tag: u32,
    allocation_size: u64,
    file_size: u64,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
    index_number: u64,
    hard_links: u32,
}

#[repr(C)]
struct Winet4VolumeInfo {
    total_size: u64,
    free_size: u64,
    label_utf16: [u16; 32],
    label_len: u32,
}

type Winet4AddDirEntryFn = unsafe extern "C" fn(
    enum_state: *mut c_void,
    name_utf16: *const u16,
    name_len: u32,
    info: *const Winet4FileInfo,
) -> c_int;

#[repr(C)]
struct Winet4Callbacks {
    user_ctx: *mut c_void,
    get_volume_info: unsafe extern "C" fn(*mut c_void, *mut Winet4VolumeInfo) -> i32,
    get_security_by_name:
        unsafe extern "C" fn(*mut c_void, *const u16, u32, *mut u32) -> i32,
    open: unsafe extern "C" fn(
        *mut c_void,
        *const u16,
        u32,
        u32,
        *mut *mut c_void,
        *mut Winet4FileInfo,
    ) -> i32,
    close: unsafe extern "C" fn(*mut c_void, *mut c_void),
    read: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        u64,
        u32,
        *mut u32,
    ) -> i32,
    get_file_info: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut Winet4FileInfo) -> i32,
    get_dir_info_by_name: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const u16,
        u32,
        *mut u16,
        *mut u32,
        *mut Winet4FileInfo,
    ) -> i32,
    read_directory: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const u16,
        u32,
        *const u16,
        u32,
        Winet4AddDirEntryFn,
        *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct Winet4MountConfig {
    mount_point_utf16: *const u16,
    volume_prefix_utf16: *const u16,
    service_account_utf16: *const u16,
    sector_size: u32,
    block_size: u32,
    volume_serial: u32,
    case_insensitive: i32,
    debug_log: i32,
}

extern "C" {
    fn winet4_winfsp_run_console(
        cfg: *const Winet4MountConfig,
        cbs: *const Winet4Callbacks,
    ) -> i32;
    fn winet4_winfsp_run_service(
        service_name_utf16: *const u16,
        cfg: *const Winet4MountConfig,
        cbs: *const Winet4Callbacks,
    ) -> i32;
}

struct FsContext {
    volume: Arc<Ext4Volume>,
}

// Compile-time guarantee: FsContext is shared across WinFsp's multi-threaded dispatcher pool.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FsContext>();
};

struct OpenHandle {
    canonical_path: String,
    meta: FileMetadata,
}

fn to_winet4_file_info(m: &FileMetadata) -> Winet4FileInfo {
    Winet4FileInfo {
        file_attributes: m.attributes,
        reparse_tag: 0,
        allocation_size: m.allocation_size,
        file_size: m.size,
        creation_time: m.creation_time,
        last_access_time: m.last_access_time,
        last_write_time: m.last_write_time,
        change_time: m.change_time,
        index_number: m.index_number,
        hard_links: 1,
    }
}

fn utf16_slice_to_string(ptr: *const u16, len: u32) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    String::from_utf16_lossy(slice)
}

fn map_err_to_ntstatus(e: &Ext4FsError) -> i32 {
    match e {
        Ext4FsError::NotFound(_) => STATUS_OBJECT_NAME_NOT_FOUND,
        Ext4FsError::NotADirectory(_) => STATUS_NOT_A_DIRECTORY,
        Ext4FsError::IsADirectory(_) => STATUS_FILE_IS_A_DIRECTORY,
        Ext4FsError::InvalidPath(_) => STATUS_OBJECT_PATH_NOT_FOUND,
        Ext4FsError::ReadOnly => STATUS_MEDIA_WRITE_PROTECTED,
        Ext4FsError::UnsupportedFeature(_) | Ext4FsError::Corrupt(_) | Ext4FsError::Io(_) => {
            STATUS_UNEXPECTED_IO_ERROR
        }
    }
}

unsafe extern "C" fn cb_get_volume_info(
    user_ctx: *mut c_void,
    out_info: *mut Winet4VolumeInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let ctx = &*(user_ctx as *const FsContext);
        let stats = ctx.volume.volume_stats();
        let out = &mut *out_info;
        out.total_size = stats.total_bytes;
        out.free_size = stats.free_bytes;
        let wide: Vec<u16> = stats.label.encode_utf16().take(31).collect();
        out.label_len = wide.len() as u32;
        for (i, ch) in wide.iter().enumerate() {
            out.label_utf16[i] = *ch;
        }
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_get_security_by_name(
    user_ctx: *mut c_void,
    path_utf16: *const u16,
    path_len: u32,
    out_attributes: *mut u32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let ctx = &*(user_ctx as *const FsContext);
        let path = utf16_slice_to_string(path_utf16, path_len);
        match ctx.volume.metadata(&path) {
            Ok(meta) => {
                if !out_attributes.is_null() {
                    *out_attributes = meta.attributes;
                }
                STATUS_SUCCESS
            }
            Err(e) => map_err_to_ntstatus(&e),
        }
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_open(
    user_ctx: *mut c_void,
    path_utf16: *const u16,
    path_len: u32,
    create_options: u32,
    out_file_ctx: *mut *mut c_void,
    out_info: *mut Winet4FileInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let ctx = &*(user_ctx as *const FsContext);
        let path = utf16_slice_to_string(path_utf16, path_len);
        let meta = match ctx.volume.metadata(&path) {
            Ok(m) => m,
            Err(e) => return map_err_to_ntstatus(&e),
        };

        if (create_options & FILE_DIRECTORY_FILE) != 0 && meta.kind != FileKind::Directory {
            return STATUS_NOT_A_DIRECTORY;
        }
        if (create_options & FILE_NON_DIRECTORY_FILE) != 0 && meta.kind == FileKind::Directory {
            return STATUS_FILE_IS_A_DIRECTORY;
        }

        if !out_info.is_null() {
            *out_info = to_winet4_file_info(&meta);
        }
        let handle = Box::new(OpenHandle {
            canonical_path: meta.canonical_path.clone(),
            meta,
        });
        *out_file_ctx = Box::into_raw(handle) as *mut c_void;
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_close(_user_ctx: *mut c_void, file_ctx: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !file_ctx.is_null() {
            let _ = Box::from_raw(file_ctx as *mut OpenHandle);
        }
    }));
}

unsafe extern "C" fn cb_read(
    user_ctx: *mut c_void,
    file_ctx: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    out_bytes_read: *mut u32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if file_ctx.is_null() || buffer.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let ctx = &*(user_ctx as *const FsContext);
        let handle = &*(file_ctx as *const OpenHandle);
        if handle.meta.kind == FileKind::Directory {
            return STATUS_FILE_IS_A_DIRECTORY;
        }
        if length == 0 {
            *out_bytes_read = 0;
            return STATUS_SUCCESS;
        }
        if offset >= handle.meta.size {
            *out_bytes_read = 0;
            return STATUS_END_OF_FILE;
        }

        let slice = std::slice::from_raw_parts_mut(buffer as *mut u8, length as usize);
        match ctx
            .volume
            .read_file_at_exact(&handle.canonical_path, offset, slice)
        {
            Ok(0) => {
                *out_bytes_read = 0;
                STATUS_END_OF_FILE
            }
            Ok(n) => {
                *out_bytes_read = n as u32;
                STATUS_SUCCESS
            }
            Err(e) => {
                *out_bytes_read = 0;
                map_err_to_ntstatus(&e)
            }
        }
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_get_file_info(
    _user_ctx: *mut c_void,
    file_ctx: *mut c_void,
    out_info: *mut Winet4FileInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if file_ctx.is_null() || out_info.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let handle = &*(file_ctx as *const OpenHandle);
        *out_info = to_winet4_file_info(&handle.meta);
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_get_dir_info_by_name(
    user_ctx: *mut c_void,
    parent_file_ctx: *mut c_void,
    child_name_utf16: *const u16,
    child_name_len: u32,
    out_canonical_name_utf16: *mut u16,
    inout_canonical_name_len: *mut u32,
    out_info: *mut Winet4FileInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if parent_file_ctx.is_null() || out_info.is_null() || inout_canonical_name_len.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let ctx = &*(user_ctx as *const FsContext);
        let parent = &*(parent_file_ctx as *const OpenHandle);
        if parent.meta.kind != FileKind::Directory {
            return STATUS_NOT_A_DIRECTORY;
        }
        let child = utf16_slice_to_string(child_name_utf16, child_name_len);
        if child.is_empty() {
            return STATUS_OBJECT_NAME_NOT_FOUND;
        }
        let joined = if parent.canonical_path == "/" {
            format!("/{}", child)
        } else {
            format!("{}/{}", parent.canonical_path, child)
        };
        let meta = match ctx.volume.metadata(&joined) {
            Ok(m) => m,
            Err(e) => return map_err_to_ntstatus(&e),
        };
        let canon_name = meta.canonical_path.rsplit('/').next().unwrap_or(&child);
        let wide: Vec<u16> = canon_name.encode_utf16().collect();
        let cap = *inout_canonical_name_len as usize;
        let copy_len = wide.len().min(cap);
        if !out_canonical_name_utf16.is_null() && copy_len > 0 {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), out_canonical_name_utf16, copy_len);
        }
        *inout_canonical_name_len = copy_len as u32;
        *out_info = to_winet4_file_info(&meta);
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

unsafe extern "C" fn cb_read_directory(
    user_ctx: *mut c_void,
    file_ctx: *mut c_void,
    _pattern_utf16: *const u16,
    _pattern_len: u32,
    marker_utf16: *const u16,
    marker_len: u32,
    add_entry: Winet4AddDirEntryFn,
    enum_state: *mut c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if file_ctx.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let ctx = &*(user_ctx as *const FsContext);
        let handle = &*(file_ctx as *const OpenHandle);
        if handle.meta.kind != FileKind::Directory {
            return STATUS_NOT_A_DIRECTORY;
        }

        let marker = if !marker_utf16.is_null() && marker_len > 0 {
            Some(utf16_slice_to_string(marker_utf16, marker_len))
        } else {
            None
        };

        let mut entries = match ctx.volume.read_dir(&handle.canonical_path) {
            Ok(e) => e,
            Err(e) => return map_err_to_ntstatus(&e),
        };
        entries.sort_by(|a, b| a.name.cmp(&b.name));

        let mut all_items: Vec<(String, Winet4FileInfo)> = Vec::with_capacity(entries.len() + 2);

        // Windows directories (other than root) include "." and "..".
        if handle.canonical_path != "/" {
            let self_info = to_winet4_file_info(&handle.meta);
            let parent_path = match handle.canonical_path.rfind('/') {
                Some(0) | None => "/",
                Some(idx) => &handle.canonical_path[..idx],
            };
            let parent_info = ctx
                .volume
                .metadata(parent_path)
                .map(|m| to_winet4_file_info(&m))
                .unwrap_or(self_info);
            all_items.push((".".to_string(), self_info));
            all_items.push(("..".to_string(), parent_info));
        }

        for e in entries {
            all_items.push((e.name, to_winet4_file_info(&e.metadata)));
        }

        let start_idx = if let Some(ref m) = marker {
            match all_items.iter().position(|(name, _)| name == m) {
                Some(pos) => pos + 1,
                None => {
                    // Fallback: resume after the first name lexicographically > marker.
                    all_items
                        .iter()
                        .position(|(name, _)| name.as_str() > m.as_str())
                        .unwrap_or(all_items.len())
                }
            }
        } else {
            0
        };

        for (name, info) in &all_items[start_idx..] {
            let wide: Vec<u16> = name.encode_utf16().collect();
            let added = add_entry(enum_state, wide.as_ptr(), wide.len() as u32, info);
            if added == 0 {
                // Buffer full; WinFsp will call again with the last added name as Marker.
                break;
            }
        }

        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_UNEXPECTED_IO_ERROR)
}

fn to_wide_z(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn uuid_to_serial(uuid: &str) -> u32 {
    let hex_only: String = uuid.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex_only.len() >= 8 {
        u32::from_str_radix(&hex_only[..8], 16).unwrap_or(0x4558_5434)
    } else {
        0x4558_5434
    }
}

/// Find the first available Windows drive letter from `E:` through `Z:`.
pub fn find_free_drive_letter() -> Result<String> {
    let mask = unsafe { GetLogicalDrives() };
    for idx in 4..26u32 {
        if (mask & (1u32 << idx)) == 0 {
            let letter = (b'A' + idx as u8) as char;
            return Ok(format!("{}:", letter));
        }
    }
    bail!("No free drive letters available (E: through Z: are all in use)")
}

/// Mount an `Ext4Volume` via WinFsp (foreground console mode or WinFsp.Launcher service mode).
pub fn run_winfsp_mount(
    volume: Arc<Ext4Volume>,
    mount_point: &str,
    sector_size: u64,
    case_insensitive: bool,
    service_account: Option<&str>,
    debug_log: bool,
) -> Result<()> {
    let stats = volume.volume_stats();
    let mount_wide = to_wide_z(mount_point);
    let svc_name_wide = to_wide_z("winet4");
    let account_wide = service_account.map(to_wide_z);

    let cfg = Winet4MountConfig {
        mount_point_utf16: mount_wide.as_ptr(),
        volume_prefix_utf16: std::ptr::null(),
        service_account_utf16: account_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
        sector_size: sector_size.clamp(512, 4096) as u32,
        block_size: stats.block_size.clamp(512, 65536) as u32,
        volume_serial: uuid_to_serial(&stats.uuid),
        case_insensitive: if case_insensitive { 1 } else { 0 },
        debug_log: if debug_log { 1 } else { 0 },
    };

    let ctx = Box::new(FsContext { volume });
    let ctx_ptr = Box::into_raw(ctx) as *mut c_void;

    let cbs = Winet4Callbacks {
        user_ctx: ctx_ptr,
        get_volume_info: cb_get_volume_info,
        get_security_by_name: cb_get_security_by_name,
        open: cb_open,
        close: cb_close,
        read: cb_read,
        get_file_info: cb_get_file_info,
        get_dir_info_by_name: cb_get_dir_info_by_name,
        read_directory: cb_read_directory,
    };

    let status = unsafe {
        if service_account.is_some() {
            winet4_winfsp_run_service(svc_name_wide.as_ptr(), &cfg, &cbs)
        } else {
            winet4_winfsp_run_console(&cfg, &cbs)
        }
    };

    unsafe {
        let _ = Box::from_raw(ctx_ptr as *mut FsContext);
    }

    if status != 0 {
        bail!(
            "WinFsp mount failed with NTSTATUS 0x{:08X}. Ensure WinFsp is installed \
             (https://winfsp.dev/rel/) and the mount point '{}' is free.",
            status as u32,
            mount_point
        );
    }
    Ok(())
}

const WINFSP_LAUNCHER_KEY: &str = r"SOFTWARE\WOW6432Node\WinFsp\Services\winet4";

/// Register `winet4` with `WinFsp.Launcher` so mounts run under `LocalSystem`
/// and drive letters appear in normal (non-elevated) Windows File Explorer.
pub fn install_winfsp_service(exe_path: &Path) -> Result<()> {
    let exe_str = exe_path
        .canonicalize()
        .unwrap_or_else(|_| exe_path.to_path_buf())
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();

    let key_wide = to_wide_z(WINFSP_LAUNCHER_KEY);
    let mut hkey: HKEY = std::ptr::null_mut();
    let res = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key_wide.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if res != ERROR_SUCCESS {
        bail!(
            "Failed to create WinFsp.Launcher registry key (Win32 error {}). Run as Administrator.",
            res
        );
    }

    let set_sz = |name: &str, val: &str| -> Result<()> {
        let n = to_wide_z(name);
        let v = to_wide_z(val);
        let r = unsafe {
            RegSetValueExW(
                hkey,
                n.as_ptr(),
                0,
                REG_SZ,
                v.as_ptr() as *const u8,
                (v.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        if r != ERROR_SUCCESS {
            bail!("RegSetValueExW({}) failed with error {}", name, r);
        }
        Ok(())
    };

    let set_dword = |name: &str, val: u32| -> Result<()> {
        let n = to_wide_z(name);
        let r = unsafe {
            RegSetValueExW(
                hkey,
                n.as_ptr(),
                0,
                REG_DWORD,
                &val as *const u32 as *const u8,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if r != ERROR_SUCCESS {
            bail!("RegSetValueExW({}) failed with error {}", name, r);
        }
        Ok(())
    };

    let outcome = (|| -> Result<()> {
        set_sz("Executable", &exe_str)?;
        set_sz("CommandLine", crate::LAUNCHER_COMMAND)?;
        set_sz("Security", "D:P(A;;RPWPLC;;;BA)(A;;RPWPLC;;;SY)")?;
        set_dword("JobControl", 1)?;
        Ok(())
    })();

    unsafe {
        RegCloseKey(hkey);
    }
    outcome.context("Failed to register winet4 with WinFsp.Launcher")
}

/// Remove `winet4` from `WinFsp.Launcher`.
pub fn uninstall_winfsp_service() -> Result<()> {
    let key_wide = to_wide_z(WINFSP_LAUNCHER_KEY);
    let res = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, key_wide.as_ptr()) };
    if res != ERROR_SUCCESS && res != 2 {
        bail!(
            "Failed to remove WinFsp.Launcher registration (Win32 error {}). Run as Administrator.",
            res
        );
    }
    Ok(())
}

fn find_launchctl() -> Result<std::path::PathBuf> {
    let candidates = [
        std::env::var_os("WINFSP_DIR")
            .map(std::path::PathBuf::from)
            .map(|p| p.join("bin").join("launchctl-x64.exe")),
        Some(std::path::PathBuf::from(
            r"C:\Program Files (x86)\WinFsp\bin\launchctl-x64.exe",
        )),
        Some(std::path::PathBuf::from(
            r"C:\Program Files\WinFsp\bin\launchctl-x64.exe",
        )),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "WinFsp launchctl-x64.exe not found. Install WinFsp from https://winfsp.dev/rel/"
            )
        })
}

/// Register the current executable with `WinFsp.Launcher` and start a background LocalSystem mount
/// (visible in normal, non-elevated Windows File Explorer).
pub fn start_via_launcher(name: &str, source: &str, mountpoint: &str) -> Result<String> {
    let exe = std::env::current_exe()?;
    install_winfsp_service(&exe)?;
    let launchctl = find_launchctl()?;

    let mp = if mountpoint.eq_ignore_ascii_case("auto") {
        find_free_drive_letter()?
    } else {
        mountpoint.to_string()
    };

    let output = std::process::Command::new(&launchctl)
        .args(["start", "winet4", name, source, &mp])
        .output()
        .with_context(|| format!("Failed to execute {}", launchctl.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() || stdout.starts_with("KO") {
        bail!(
            "WinFsp.Launcher failed to start mount '{}' ({} -> {}): {} {}\n\
             Ensure you are running as Administrator (e.g. `sudo .\\winet4-x64.exe start {} {}`).",
            name,
            source,
            mp,
            stdout,
            stderr,
            source,
            mp
        );
    }

    // Wait up to 5 seconds for the mounted drive/folder to become visible.
    let probe = if mp.ends_with(':') {
        format!(r"{}\", mp)
    } else {
        mp.clone()
    };
    for _ in 0..25 {
        if Path::new(&probe).exists() {
            return Ok(mp);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    bail!(
        "WinFsp.Launcher started '{}' but '{}' did not become reachable within 5s. \
         Check Windows Event Viewer (Application log, source WinFsp) or test with `winet4 mount {} {} --debug`.",
        name,
        mp,
        source,
        mp
    )
}

/// Stop a running `WinFsp.Launcher` mount instance.
pub fn stop_via_launcher(name: &str) -> Result<()> {
    let launchctl = find_launchctl()?;
    let output = std::process::Command::new(&launchctl)
        .args(["stop", "winet4", name])
        .output()
        .with_context(|| format!("Failed to execute {}", launchctl.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() || stdout.starts_with("KO") {
        bail!(
            "WinFsp.Launcher failed to stop '{}': {} {}",
            name,
            stdout,
            stderr
        );
    }
    Ok(())
}

/// List active `winet4` instances managed by `WinFsp.Launcher`.
pub fn list_via_launcher() -> Result<Vec<String>> {
    let launchctl = find_launchctl()?;
    let output = std::process::Command::new(&launchctl)
        .arg("list")
        .output()
        .with_context(|| format!("Failed to execute {}", launchctl.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut active = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("winet4 ") {
            active.push(rest.trim().to_string());
        }
    }
    Ok(active)
}
