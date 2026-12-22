#ifndef WINET4_WINFSP_BRIDGE_H
#define WINET4_WINFSP_BRIDGE_H

#include <stdint.h>
#include <stddef.h>

#ifdef _WIN32
#include <windows.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct Winet4FileInfo {
    uint32_t file_attributes;
    uint32_t reparse_tag;
    uint64_t allocation_size;
    uint64_t file_size;
    uint64_t creation_time;
    uint64_t last_access_time;
    uint64_t last_write_time;
    uint64_t change_time;
    uint64_t index_number;
    uint32_t hard_links;
} Winet4FileInfo;

typedef struct Winet4VolumeInfo {
    uint64_t total_size;
    uint64_t free_size;
    uint16_t label_utf16[32];
    uint32_t label_len; /* number of UTF-16 code units, <= 31 */
} Winet4VolumeInfo;

typedef int (*Winet4AddDirEntryFn)(
    void *enum_state,
    const uint16_t *name_utf16,
    uint32_t name_len,
    const Winet4FileInfo *info
);

typedef struct Winet4Callbacks {
    void *user_ctx;
    int32_t (*get_volume_info)(void *user_ctx, Winet4VolumeInfo *out_info);
    int32_t (*get_security_by_name)(
        void *user_ctx,
        const uint16_t *path_utf16,
        uint32_t path_len,
        uint32_t *out_attributes
    );
    int32_t (*open)(
        void *user_ctx,
        const uint16_t *path_utf16,
        uint32_t path_len,
        uint32_t create_options,
        void **out_file_ctx,
        Winet4FileInfo *out_info
    );
    void (*close)(void *user_ctx, void *file_ctx);
    int32_t (*read)(
        void *user_ctx,
        void *file_ctx,
        void *buffer,
        uint64_t offset,
        uint32_t length,
        uint32_t *out_bytes_read
    );
    int32_t (*get_file_info)(
        void *user_ctx,
        void *file_ctx,
        Winet4FileInfo *out_info
    );
    int32_t (*get_dir_info_by_name)(
        void *user_ctx,
        void *parent_file_ctx,
        const uint16_t *child_name_utf16,
        uint32_t child_name_len,
        uint16_t *out_canonical_name_utf16,
        uint32_t *inout_canonical_name_len,
        Winet4FileInfo *out_info
    );
    int32_t (*read_directory)(
        void *user_ctx,
        void *file_ctx,
        const uint16_t *pattern_utf16,
        uint32_t pattern_len,
        const uint16_t *marker_utf16,
        uint32_t marker_len,
        Winet4AddDirEntryFn add_entry,
        void *enum_state
    );
} Winet4Callbacks;

typedef struct Winet4MountConfig {
    const uint16_t *mount_point_utf16; /* e.g. L"L:" or L"C:\\mnt\\linux" */
    const uint16_t *volume_prefix_utf16; /* NULL for local drive */
    const uint16_t *service_account_utf16; /* WinFsp %U, NULL for foreground */
    uint32_t sector_size;
    uint32_t block_size;
    uint32_t volume_serial;
    int32_t case_insensitive;
    int32_t debug_log;
} Winet4MountConfig;

/* Returns 0 on clean exit, or NTSTATUS error code on failure. */
int32_t winet4_winfsp_run_console(
    const Winet4MountConfig *cfg,
    const Winet4Callbacks *cbs
);

/* Runs under WinFsp.Launcher / Windows SCM as a service. */
int32_t winet4_winfsp_run_service(
    const uint16_t *service_name_utf16,
    const Winet4MountConfig *cfg,
    const Winet4Callbacks *cbs
);

#ifdef __cplusplus
}
#endif
#endif /* _WIN32 */
#endif /* WINET4_WINFSP_BRIDGE_H */
