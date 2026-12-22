#include "winfsp_bridge.h"

#include <winfsp/winfsp.h>
#include <sddl.h>
#include <stdio.h>
#include <string.h>

typedef struct Winet4HostState {
    Winet4Callbacks cbs;
    Winet4MountConfig cfg;
    PSECURITY_DESCRIPTOR ro_sd;
    DWORD ro_sd_size;
    FSP_FILE_SYSTEM *fs;
} Winet4HostState;

typedef struct Winet4DirEnumState {
    PVOID buffer;
    ULONG length;
    PULONG bytes_transferred;
} Winet4DirEnumState;

static HANDLE g_stop_event = NULL;

static void copy_file_info(const Winet4FileInfo *src, FSP_FSCTL_FILE_INFO *dst) {
    memset(dst, 0, sizeof(*dst));
    dst->FileAttributes = src->file_attributes;
    dst->ReparseTag = src->reparse_tag;
    dst->AllocationSize = src->allocation_size;
    dst->FileSize = src->file_size;
    dst->CreationTime = src->creation_time;
    dst->LastAccessTime = src->last_access_time;
    dst->LastWriteTime = src->last_write_time;
    dst->ChangeTime = src->change_time;
    dst->IndexNumber = src->index_number;
    dst->HardLinks = src->hard_links;
}

static NTSTATUS copy_ro_security(
    Winet4HostState *host,
    PSECURITY_DESCRIPTOR sd_out,
    SIZE_T *sd_size_inout
) {
    if (!sd_size_inout) {
        return STATUS_SUCCESS;
    }
    SIZE_T cap = *sd_size_inout;
    *sd_size_inout = host->ro_sd_size;
    if (!sd_out) {
        return STATUS_SUCCESS;
    }
    if (cap < host->ro_sd_size) {
        return STATUS_BUFFER_OVERFLOW;
    }
    memcpy(sd_out, host->ro_sd, host->ro_sd_size);
    return STATUS_SUCCESS;
}

static NTSTATUS NTAPI cb_get_volume_info(
    FSP_FILE_SYSTEM *fs,
    FSP_FSCTL_VOLUME_INFO *volume_info
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    Winet4VolumeInfo vi;
    memset(&vi, 0, sizeof(vi));

    NTSTATUS st = (NTSTATUS)host->cbs.get_volume_info(host->cbs.user_ctx, &vi);
    if (!NT_SUCCESS(st)) {
        return st;
    }

    volume_info->TotalSize = vi.total_size;
    volume_info->FreeSize = vi.free_size;
    uint32_t units = vi.label_len;
    if (units > 31) {
        units = 31;
    }
    volume_info->VolumeLabelLength = (UINT16)(units * sizeof(WCHAR));
    if (units > 0) {
        memcpy(volume_info->VolumeLabel, vi.label_utf16, units * sizeof(WCHAR));
    }
    return STATUS_SUCCESS;
}

static NTSTATUS NTAPI cb_get_security_by_name(
    FSP_FILE_SYSTEM *fs,
    PWSTR file_name,
    PUINT32 file_attributes,
    PSECURITY_DESCRIPTOR security_descriptor,
    SIZE_T *security_descriptor_size
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    uint32_t path_len = file_name ? (uint32_t)wcslen(file_name) : 0;
    uint32_t attrs = 0;

    NTSTATUS st = (NTSTATUS)host->cbs.get_security_by_name(
        host->cbs.user_ctx,
        (const uint16_t *)file_name,
        path_len,
        &attrs
    );
    if (!NT_SUCCESS(st)) {
        return st;
    }
    if (file_attributes) {
        *file_attributes = attrs;
    }
    return copy_ro_security(host, security_descriptor, security_descriptor_size);
}

static NTSTATUS NTAPI cb_open(
    FSP_FILE_SYSTEM *fs,
    PWSTR file_name,
    UINT32 create_options,
    UINT32 granted_access,
    PVOID *file_context,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)granted_access;
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    uint32_t path_len = file_name ? (uint32_t)wcslen(file_name) : 0;
    Winet4FileInfo fi;
    memset(&fi, 0, sizeof(fi));

    NTSTATUS st = (NTSTATUS)host->cbs.open(
        host->cbs.user_ctx,
        (const uint16_t *)file_name,
        path_len,
        create_options,
        file_context,
        &fi
    );
    if (!NT_SUCCESS(st)) {
        return st;
    }
    if (file_info) {
        copy_file_info(&fi, file_info);
    }
    return STATUS_SUCCESS;
}

static VOID NTAPI cb_close(FSP_FILE_SYSTEM *fs, PVOID file_context) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    if (file_context) {
        host->cbs.close(host->cbs.user_ctx, file_context);
    }
}

static NTSTATUS NTAPI cb_read(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PVOID buffer,
    UINT64 offset,
    ULONG length,
    PULONG bytes_transferred
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    uint32_t read_n = 0;
    NTSTATUS st = (NTSTATUS)host->cbs.read(
        host->cbs.user_ctx,
        file_context,
        buffer,
        offset,
        (uint32_t)length,
        &read_n
    );
    if (bytes_transferred) {
        *bytes_transferred = read_n;
    }
    return st;
}

static NTSTATUS NTAPI cb_get_file_info(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    FSP_FSCTL_FILE_INFO *file_info
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    Winet4FileInfo fi;
    memset(&fi, 0, sizeof(fi));
    NTSTATUS st = (NTSTATUS)host->cbs.get_file_info(host->cbs.user_ctx, file_context, &fi);
    if (!NT_SUCCESS(st)) {
        return st;
    }
    if (file_info) {
        copy_file_info(&fi, file_info);
    }
    return STATUS_SUCCESS;
}

static NTSTATUS NTAPI cb_get_security(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PSECURITY_DESCRIPTOR security_descriptor,
    SIZE_T *security_descriptor_size
) {
    (void)file_context;
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    return copy_ro_security(host, security_descriptor, security_descriptor_size);
}

static int add_dir_entry_trampoline(
    void *enum_state_ptr,
    const uint16_t *name_utf16,
    uint32_t name_len,
    const Winet4FileInfo *info
) {
    Winet4DirEnumState *st = (Winet4DirEnumState *)enum_state_ptr;
    BYTE stack_buf[sizeof(FSP_FSCTL_DIR_INFO) + 512 * sizeof(WCHAR)];
    if (name_len > 511) {
        name_len = 511;
    }
    FSP_FSCTL_DIR_INFO *dir_info = (FSP_FSCTL_DIR_INFO *)stack_buf;
    memset(dir_info, 0, sizeof(FSP_FSCTL_DIR_INFO));
    dir_info->Size = (UINT16)(sizeof(FSP_FSCTL_DIR_INFO) + name_len * sizeof(WCHAR));
    copy_file_info(info, &dir_info->FileInfo);
    if (name_len > 0) {
        memcpy(dir_info->FileNameBuf, name_utf16, name_len * sizeof(WCHAR));
    }
    return FspFileSystemAddDirInfo(dir_info, st->buffer, st->length, st->bytes_transferred) ? 1 : 0;
}

static NTSTATUS NTAPI cb_read_directory(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PWSTR pattern,
    PWSTR marker,
    PVOID buffer,
    ULONG length,
    PULONG bytes_transferred
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    if (bytes_transferred) {
        *bytes_transferred = 0;
    }
    Winet4DirEnumState enum_state;
    enum_state.buffer = buffer;
    enum_state.length = length;
    enum_state.bytes_transferred = bytes_transferred;

    uint32_t pattern_len = pattern ? (uint32_t)wcslen(pattern) : 0;
    uint32_t marker_len = marker ? (uint32_t)wcslen(marker) : 0;

    NTSTATUS st = (NTSTATUS)host->cbs.read_directory(
        host->cbs.user_ctx,
        file_context,
        (const uint16_t *)pattern,
        pattern_len,
        (const uint16_t *)marker,
        marker_len,
        add_dir_entry_trampoline,
        &enum_state
    );
    if (NT_SUCCESS(st)) {
        FspFileSystemAddDirInfo(NULL, buffer, length, bytes_transferred);
    }
    return st;
}

static NTSTATUS NTAPI cb_create_ro(
    FSP_FILE_SYSTEM *fs,
    PWSTR file_name,
    UINT32 create_options,
    UINT32 granted_access,
    UINT32 file_attributes,
    PSECURITY_DESCRIPTOR security_descriptor,
    UINT64 allocation_size,
    PVOID *file_context,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)fs; (void)file_name; (void)create_options; (void)granted_access;
    (void)file_attributes; (void)security_descriptor; (void)allocation_size;
    (void)file_context; (void)file_info;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_overwrite_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    UINT32 file_attributes,
    BOOLEAN replace_file_attributes,
    UINT64 allocation_size,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)fs; (void)file_context; (void)file_attributes;
    (void)replace_file_attributes; (void)allocation_size; (void)file_info;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static VOID NTAPI cb_cleanup(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PWSTR file_name,
    ULONG flags
) {
    (void)fs; (void)file_context; (void)file_name; (void)flags;
}

static NTSTATUS NTAPI cb_write_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PVOID buffer,
    UINT64 offset,
    ULONG length,
    BOOLEAN write_to_eof,
    BOOLEAN constrained_io,
    PULONG bytes_transferred,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)fs; (void)file_context; (void)buffer; (void)offset; (void)length;
    (void)write_to_eof; (void)constrained_io; (void)file_info;
    if (bytes_transferred) {
        *bytes_transferred = 0;
    }
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_flush(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    FSP_FSCTL_FILE_INFO *file_info
) {
    if (!file_context) {
        return STATUS_SUCCESS;
    }
    return cb_get_file_info(fs, file_context, file_info);
}

static NTSTATUS NTAPI cb_set_basic_info_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    UINT32 file_attributes,
    UINT64 creation_time,
    UINT64 last_access_time,
    UINT64 last_write_time,
    UINT64 change_time,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)fs; (void)file_context; (void)file_attributes; (void)creation_time;
    (void)last_access_time; (void)last_write_time; (void)change_time; (void)file_info;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_set_file_size_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    UINT64 new_size,
    BOOLEAN set_allocation_size,
    FSP_FSCTL_FILE_INFO *file_info
) {
    (void)fs; (void)file_context; (void)new_size;
    (void)set_allocation_size; (void)file_info;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_can_delete_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PWSTR file_name
) {
    (void)fs; (void)file_context; (void)file_name;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_rename_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PWSTR file_name,
    PWSTR new_file_name,
    BOOLEAN replace_if_exists
) {
    (void)fs; (void)file_context; (void)file_name;
    (void)new_file_name; (void)replace_if_exists;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_set_security_ro(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    SECURITY_INFORMATION security_information,
    PSECURITY_DESCRIPTOR modification_descriptor
) {
    (void)fs; (void)file_context; (void)security_information; (void)modification_descriptor;
    return STATUS_MEDIA_WRITE_PROTECTED;
}

static NTSTATUS NTAPI cb_get_dir_info_by_name(
    FSP_FILE_SYSTEM *fs,
    PVOID file_context,
    PWSTR file_name,
    FSP_FSCTL_DIR_INFO *dir_info
) {
    Winet4HostState *host = (Winet4HostState *)fs->UserContext;
    uint32_t name_len = file_name ? (uint32_t)wcslen(file_name) : 0;
    uint16_t canon_buf[512];
    uint32_t canon_len = 511;
    Winet4FileInfo fi;
    memset(&fi, 0, sizeof(fi));

    NTSTATUS st = (NTSTATUS)host->cbs.get_dir_info_by_name(
        host->cbs.user_ctx,
        file_context,
        (const uint16_t *)file_name,
        name_len,
        canon_buf,
        &canon_len,
        &fi
    );
    if (!NT_SUCCESS(st)) {
        return st;
    }
    if (canon_len > 255) {
        canon_len = 255;
    }
    memset(dir_info, 0, sizeof(FSP_FSCTL_DIR_INFO));
    dir_info->Size = (UINT16)(sizeof(FSP_FSCTL_DIR_INFO) + canon_len * sizeof(WCHAR));
    copy_file_info(&fi, &dir_info->FileInfo);
    if (canon_len > 0) {
        memcpy(dir_info->FileNameBuf, canon_buf, canon_len * sizeof(WCHAR));
    }
    return STATUS_SUCCESS;
}

static FSP_FILE_SYSTEM_INTERFACE g_winet4_interface = {
    .GetVolumeInfo = cb_get_volume_info,
    .GetSecurityByName = cb_get_security_by_name,
    .Create = cb_create_ro,
    .Open = cb_open,
    .Overwrite = cb_overwrite_ro,
    .Cleanup = cb_cleanup,
    .Close = cb_close,
    .Read = cb_read,
    .Write = cb_write_ro,
    .Flush = cb_flush,
    .GetFileInfo = cb_get_file_info,
    .SetBasicInfo = cb_set_basic_info_ro,
    .SetFileSize = cb_set_file_size_ro,
    .CanDelete = cb_can_delete_ro,
    .Rename = cb_rename_ro,
    .GetSecurity = cb_get_security,
    .SetSecurity = cb_set_security_ro,
    .ReadDirectory = cb_read_directory,
    .GetDirInfoByName = cb_get_dir_info_by_name,
};

/* Use the same protected DACL for every file and directory. Linux mode bits
 * do not map to Windows identities. Never fall back to a public descriptor. */
static NTSTATUS init_mount_security(Winet4HostState *host) {
    union {
        TOKEN_USER token_user;
        BYTE bytes[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE];
    } user;
    HANDLE token;
    DWORD size;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
        return FspNtStatusFromWin32(GetLastError());
    }
    if (!GetTokenInformation(token, TokenUser, &user, sizeof(user), &size)) {
        DWORD error = GetLastError();
        CloseHandle(token);
        return FspNtStatusFromWin32(error);
    }
    CloseHandle(token);
    PSID sid = user.token_user.User.Sid;

    PCWSTR account = (PCWSTR)host->cfg.service_account_utf16;
    if (account) {
        /* Only the LocalSystem service can use the account supplied by
         * WinFsp.Launcher. A console user cannot override their own SID. */
        if (!IsWellKnownSid(sid, WinLocalSystemSid)) {
            return STATUS_ACCESS_DENIED;
        }
        WCHAR domain[256];
        DWORD domain_size = _countof(domain);
        SID_NAME_USE type;
        PCWSTR separator = wcschr(account, L'\\');
        if (!separator || separator == account || !separator[1]) {
            return STATUS_INVALID_PARAMETER;
        }
        sid = user.bytes;
        size = sizeof(user.bytes);
        if (!LookupAccountNameW(NULL, account, sid, &size, domain, &domain_size, &type)) {
            return FspNtStatusFromWin32(GetLastError());
        }
        if (type != SidTypeUser && !IsWellKnownSid(sid, WinLocalSystemSid)) {
            return STATUS_INVALID_PARAMETER;
        }
    }

    /* Only interpolate the OS-generated SID, never the input account name. */
    PWSTR sid_string;
    if (!ConvertSidToStringSidW(sid, &sid_string)) {
        return FspNtStatusFromWin32(GetLastError());
    }
    WCHAR sddl[256];
    int length = _snwprintf_s(sddl, _countof(sddl), _TRUNCATE,
        L"O:SYG:SYD:P(A;;FRFX;;;SY)(A;;FRFX;;;%ls)", sid_string);
    LocalFree(sid_string);
    if (length < 0) {
        return STATUS_BUFFER_OVERFLOW;
    }
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl,
            SDDL_REVISION_1,
            &host->ro_sd,
            &host->ro_sd_size)) {
        return FspNtStatusFromWin32(GetLastError());
    }
    return STATUS_SUCCESS;
}

static NTSTATUS init_host_and_start(Winet4HostState *host) {
    NTSTATUS st = FspLoad(NULL);
    if (!NT_SUCCESS(st)) {
        return st;
    }

    st = init_mount_security(host);
    if (!NT_SUCCESS(st)) {
        return st;
    }

    FSP_FSCTL_VOLUME_PARAMS vp;
    memset(&vp, 0, sizeof(vp));
    vp.Version = sizeof(FSP_FSCTL_VOLUME_PARAMS);
    uint32_t sector = host->cfg.sector_size >= 512 ? host->cfg.sector_size : 512;
    uint32_t block = host->cfg.block_size >= sector ? host->cfg.block_size : sector;
    uint32_t spau = block / sector;
    if (spau == 0) {
        spau = 1;
    }
    vp.SectorSize = (UINT16)sector;
    vp.SectorsPerAllocationUnit = (UINT16)spau;
    vp.MaxComponentLength = 255;
    vp.VolumeSerialNumber = host->cfg.volume_serial;
    vp.FileInfoTimeout = 1000;
    vp.CaseSensitiveSearch = host->cfg.case_insensitive ? 0 : 1;
    vp.CasePreservedNames = 1;
    vp.UnicodeOnDisk = 1;
    vp.PersistentAcls = 0;
    vp.ReadOnlyVolume = 1;
    vp.PostCleanupWhenModifiedOnly = 1;
    vp.PassQueryDirectoryPattern = 0;
    vp.UmFileContextIsUserContext2 = 1;
    wcscpy_s(vp.FileSystemName, sizeof(vp.FileSystemName) / sizeof(WCHAR), L"ext4");
    if (host->cfg.volume_prefix_utf16 && host->cfg.volume_prefix_utf16[0] != 0) {
        wcscpy_s(vp.Prefix, sizeof(vp.Prefix) / sizeof(WCHAR), (const wchar_t *)host->cfg.volume_prefix_utf16);
    }

    st = FspFileSystemCreate(
        vp.Prefix[0] ? L"" FSP_FSCTL_NET_DEVICE_NAME : L"" FSP_FSCTL_DISK_DEVICE_NAME,
        &vp,
        &g_winet4_interface,
        &host->fs
    );
    if (!NT_SUCCESS(st)) {
        LocalFree(host->ro_sd);
        host->ro_sd = NULL;
        return st;
    }

    host->fs->UserContext = host;
    if (host->cfg.debug_log) {
        FspDebugLogSetHandle(GetStdHandle(STD_ERROR_HANDLE));
        FspFileSystemSetDebugLog(host->fs, (UINT32)-1);
    }

    st = FspFileSystemSetMountPoint(host->fs, (PWSTR)host->cfg.mount_point_utf16);
    if (!NT_SUCCESS(st)) {
        FspFileSystemDelete(host->fs);
        host->fs = NULL;
        LocalFree(host->ro_sd);
        host->ro_sd = NULL;
        return st;
    }

    st = FspFileSystemStartDispatcher(host->fs, 0);
    if (!NT_SUCCESS(st)) {
        FspFileSystemDelete(host->fs);
        host->fs = NULL;
        LocalFree(host->ro_sd);
        host->ro_sd = NULL;
        return st;
    }

    return STATUS_SUCCESS;
}

static void stop_and_destroy_host(Winet4HostState *host) {
    if (host->fs) {
        FspFileSystemStopDispatcher(host->fs);
        FspFileSystemDelete(host->fs);
        host->fs = NULL;
    }
    if (host->ro_sd) {
        LocalFree(host->ro_sd);
        host->ro_sd = NULL;
    }
}

static BOOL WINAPI console_ctrl_handler(DWORD ctrl_type) {
    (void)ctrl_type;
    if (g_stop_event) {
        SetEvent(g_stop_event);
        return TRUE;
    }
    return FALSE;
}

int32_t winet4_winfsp_run_console(
    const Winet4MountConfig *cfg,
    const Winet4Callbacks *cbs
) {
    Winet4HostState host;
    memset(&host, 0, sizeof(host));
    host.cfg = *cfg;
    host.cbs = *cbs;

    NTSTATUS st = init_host_and_start(&host);
    if (!NT_SUCCESS(st)) {
        return (int32_t)st;
    }

    g_stop_event = CreateEventW(NULL, TRUE, FALSE, NULL);
    SetConsoleCtrlHandler(console_ctrl_handler, TRUE);

    if (g_stop_event) {
        WaitForSingleObject(g_stop_event, INFINITE);
        CloseHandle(g_stop_event);
        g_stop_event = NULL;
    }

    SetConsoleCtrlHandler(console_ctrl_handler, FALSE);
    stop_and_destroy_host(&host);
    return 0;
}

static Winet4HostState *g_service_host = NULL;

static NTSTATUS svc_on_start(FSP_SERVICE *service, ULONG argc, PWSTR *argv) {
    (void)service;
    (void)argc;
    (void)argv;
    return init_host_and_start(g_service_host);
}

static NTSTATUS svc_on_stop(FSP_SERVICE *service) {
    (void)service;
    stop_and_destroy_host(g_service_host);
    return STATUS_SUCCESS;
}

int32_t winet4_winfsp_run_service(
    const uint16_t *service_name_utf16,
    const Winet4MountConfig *cfg,
    const Winet4Callbacks *cbs
) {
    Winet4HostState host;
    memset(&host, 0, sizeof(host));
    host.cfg = *cfg;
    host.cbs = *cbs;
    g_service_host = &host;

    NTSTATUS st = FspLoad(NULL);
    if (!NT_SUCCESS(st)) {
        g_service_host = NULL;
        return (int32_t)st;
    }

    FSP_SERVICE *service = NULL;
    st = FspServiceCreate(
        (PWSTR)service_name_utf16,
        svc_on_start,
        svc_on_stop,
        NULL,
        &service
    );
    if (!NT_SUCCESS(st)) {
        g_service_host = NULL;
        return (int32_t)st;
    }

    FspServiceAllowConsoleMode(service);
    st = FspServiceLoop(service);
    FspServiceDelete(service);
    g_service_host = NULL;
    return NT_SUCCESS(st) ? 0 : (int32_t)st;
}
