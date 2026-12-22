#[cfg(windows)]
mod raw_disk_win;
#[cfg(windows)]
mod winfsp_host;

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};

use winet4_core::fs::MountOptions;
use winet4_core::{
    scan_partitions, BlockSource, Ext4Volume, FileBlockSource, FileKind, SliceBlockSource,
};

#[cfg(windows)]
const MOUNT_PERMISSIONS: &str = "The mounting Windows account and SYSTEM can read all files. \
    Linux permissions are not enforced.";

// WinFsp quotes each replacement and derives %U from its authenticated
// client token. The service's own token is SYSTEM.
#[cfg(any(windows, test))]
const LAUNCHER_COMMAND: &str = "mount --service-account %U -- %1 %2";

#[derive(Parser)]
#[command(
    name = "winet4",
    version,
    about = "Read-only native Windows ext2/ext3/ext4 filesystem driver (WinFsp)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan physical disks (including Disk 0) or a disk image for ext2/ext3/ext4 partitions
    List {
        /// Optional disk image file to inspect instead of physical Windows disks
        #[arg(long)]
        image: Option<PathBuf>,
    },
    /// Show ext2/ext3/ext4 superblock and volume information
    Info {
        /// Source: disk0p4, auto, UUID=..., LABEL=..., Windows raw device path, or image file
        source: String,
        /// 1-based partition number inside a GPT/MBR disk image
        #[arg(long)]
        part: Option<u32>,
    },
    /// List files inside a directory without mounting
    Ls {
        source: String,
        #[arg(default_value = "/")]
        path: String,
        #[arg(long)]
        part: Option<u32>,
    },
    /// Print file contents to stdout without mounting
    Cat {
        source: String,
        path: String,
        #[arg(long)]
        part: Option<u32>,
    },
    /// Mount an ext2/ext3/ext4 partition or image read-only as a Windows drive letter or folder
    Mount {
        /// Source: auto, disk0p4, UUID=..., LABEL=..., \\?\GLOBALROOT\..., or image file
        source: String,
        /// Drive letter (e.g. L:), 'auto' for next free letter, or empty directory path (e.g. C:\mnt\linux)
        #[arg(default_value = "auto")]
        mountpoint: String,
        /// 1-based partition number when mounting from a GPT/MBR disk image
        #[arg(long)]
        part: Option<u32>,
        /// Use case-sensitive lookups instead of Windows-friendly case-insensitive fallback
        #[arg(long)]
        case_sensitive: bool,
        /// Account supplied by WinFsp.Launcher for a background mount
        #[arg(long, hide = true)]
        service_account: Option<String>,
        /// Enable verbose WinFsp debug logging to stderr
        #[arg(long)]
        debug: bool,
    },
    /// Mount in background via WinFsp.Launcher (LocalSystem — visible in normal File Explorer)
    Start {
        /// Source: auto, disk0p1, UUID=..., LABEL=..., \\?\GLOBALROOT\..., or image file
        source: String,
        /// Drive letter (e.g. L:), 'auto' for next free letter, or empty folder path
        #[arg(default_value = "auto")]
        mountpoint: String,
        /// Instance name for stopping later with `winet4 stop <name>`
        #[arg(long, default_value = "linux")]
        name: String,
    },
    /// Unmount a background WinFsp.Launcher mount started with `winet4 start`
    Stop {
        /// Instance name to stop (defaults to 'linux')
        #[arg(default_value = "linux")]
        name: String,
    },
    /// Show active background winet4 mounts managed by WinFsp.Launcher
    Status,
    /// Register winet4 with WinFsp.Launcher so mounts run as LocalSystem and appear in File Explorer
    InstallService,
    /// Unregister winet4 from WinFsp.Launcher
    UninstallService,
}

fn open_source(source: &str, part_override: Option<u32>) -> Result<(Arc<dyn BlockSource>, String)> {
    // If it exists as a regular file on disk, treat as an image file.
    let as_path = PathBuf::from(source);
    if as_path.is_file() {
        let file_src: Arc<dyn BlockSource> = Arc::new(
            FileBlockSource::open(&as_path, 512)
                .with_context(|| format!("Failed to open image file '{}'", as_path.display()))?,
        );
        let parts = scan_partitions(Arc::clone(&file_src))?;
        if let Some(pnum) = part_override {
            let p = parts
                .into_iter()
                .find(|p| p.partition_number == pnum)
                .ok_or_else(|| {
                    anyhow!(
                        "Partition {} not found in image '{}'",
                        pnum,
                        as_path.display()
                    )
                })?;
            let slice = SliceBlockSource::new(file_src, p.start_offset, p.size_bytes)?;
            return Ok((
                Arc::new(slice),
                format!("{} (partition {})", as_path.display(), pnum),
            ));
        }
        // Auto-select single ext4 partition inside a GPT/MBR disk image if present.
        if let Some(p) = parts.iter().find(|p| p.ext4.is_some()) {
            if p.partition_number > 0 {
                let slice = SliceBlockSource::new(file_src, p.start_offset, p.size_bytes)?;
                return Ok((
                    Arc::new(slice),
                    format!(
                        "{} (auto-selected partition {})",
                        as_path.display(),
                        p.partition_number
                    ),
                ));
            }
        }
        return Ok((file_src, as_path.display().to_string()));
    }

    #[cfg(windows)]
    {
        if let Ok(found) = raw_disk_win::open_windows_target(source) {
            return Ok(found);
        }
    }

    bail!(
        "Could not open source '{}'. Pass an existing image path, 'auto', 'disk0pN', 'UUID=...', or a Windows raw device path.",
        source
    )
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.2} {}", val, UNITS[idx])
    }
}

fn cmd_list(image: Option<PathBuf>) -> Result<()> {
    if let Some(img) = image {
        let src: Arc<dyn BlockSource> = Arc::new(
            FileBlockSource::open(&img, 512)
                .with_context(|| format!("Failed to open '{}'", img.display()))?,
        );
        let parts = scan_partitions(src)?;
        if parts.is_empty() {
            println!("No partitions or ext filesystems found in {}", img.display());
            return Ok(());
        }
        println!("{:<6} {:<10} {:<12} {:<8} {:<16} {}", "PART", "SCHEME", "SIZE", "FS", "LABEL", "UUID / TYPE");
        for p in parts {
            let fs = p.ext4.as_ref().map(|s| s.fs_type).unwrap_or("-");
            let label = p
                .ext4
                .as_ref()
                .map(|s| if s.label.is_empty() { "(none)" } else { s.label.as_str() })
                .unwrap_or("-");
            let detail = p
                .ext4
                .as_ref()
                .map(|s| s.uuid.as_str())
                .unwrap_or(p.type_id.as_str());
            println!(
                "{:<6} {:<10?} {:<12} {:<8} {:<16} {}",
                p.partition_number,
                p.scheme,
                format_bytes(p.size_bytes),
                fs,
                label,
                detail
            );
        }
        return Ok(());
    }

    #[cfg(windows)]
    {
        let parts = raw_disk_win::discover_ext4_partitions()?;
        if parts.is_empty() {
            println!("No ext2/ext3/ext4 partitions found on attached physical disks.");
            return Ok(());
        }
        println!(
            "{:<10} {:<6} {:<12} {:<16} {:<38} {}",
            "ID", "FS", "SIZE", "LABEL", "UUID", "DEVICE PATH"
        );
        for p in parts {
            let label = if p.superblock.label.is_empty() {
                "(none)"
            } else {
                &p.superblock.label
            };
            println!(
                "{:<10} {:<6} {:<12} {:<16} {:<38} {}",
                p.short_id,
                p.superblock.fs_type,
                format_bytes(p.size_bytes),
                label,
                p.superblock.uuid,
                p.device_path
            );
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        bail!("Physical Windows disk scanning requires Windows. Pass --image <file> on Linux/macOS.");
    }
}

fn cmd_info(source: &str, part: Option<u32>) -> Result<()> {
    let (src, desc) = open_source(source, part)?;
    let vol = Ext4Volume::open(src, MountOptions::default())?;
    let sb = vol.superblock();
    println!("Source:         {}", desc);
    println!("Filesystem:     {} (read-only)", sb.fs_type);
    println!("Label:          {}", if sb.label.is_empty() { "(none)" } else { &sb.label });
    println!("UUID:           {}", sb.uuid);
    println!("Block size:     {} bytes", sb.block_size);
    println!("Total size:     {} ({} bytes)", format_bytes(sb.total_bytes), sb.total_bytes);
    println!("Free space:     {} ({} bytes)", format_bytes(sb.free_bytes), sb.free_bytes);
    let journal = if sb.needs_journal_recovery {
        "yes (journal overlay in memory, no disk repair)"
    } else {
        "no"
    };
    println!("Dirty journal:  {journal}");
    println!("Features:       {}", sb.feature_names().join(", "));
    Ok(())
}

fn cmd_ls(source: &str, path: &str, part: Option<u32>) -> Result<()> {
    let (src, _desc) = open_source(source, part)?;
    let vol = Ext4Volume::open(src, MountOptions::default())?;
    let mut entries = vol.read_dir(path)?;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        let kind_ch = match e.metadata.kind {
            FileKind::Directory => 'd',
            FileKind::Symlink => 'l',
            FileKind::Regular => '-',
            FileKind::Other => '?',
        };
        println!("{}{:04o} {:>12}  {}", kind_ch, e.metadata.mode & 0o7777, e.metadata.size, e.name);
    }
    Ok(())
}

fn cmd_cat(source: &str, path: &str, part: Option<u32>) -> Result<()> {
    let (src, _desc) = open_source(source, part)?;
    let vol = Ext4Volume::open(src, MountOptions::default())?;
    let resolved = vol.resolve_path(path)?;
    let mut offset = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut stdout = io::stdout().lock();
    loop {
        let n = vol.read_file_at_exact(&resolved, offset, &mut buf)?;
        if n == 0 {
            break;
        }
        stdout.write_all(&buf[..n])?;
        offset += n as u64;
    }
    stdout.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::List { image } => cmd_list(image),
        Commands::Info { source, part } => cmd_info(&source, part),
        Commands::Ls { source, path, part } => cmd_ls(&source, &path, part),
        Commands::Cat { source, path, part } => cmd_cat(&source, &path, part),
        Commands::Mount {
            source,
            mountpoint,
            part,
            case_sensitive,
            service_account,
            debug,
        } => {
            #[cfg(windows)]
            {
                let (src, desc) = open_source(&source, part)?;
                let sector_size = src.sector_size();
                let opts = MountOptions {
                    case_insensitive: !case_sensitive,
                    hide_dotfiles: true,
                };
                let vol = Arc::new(Ext4Volume::open(src, opts)?);
                let mp = if mountpoint.eq_ignore_ascii_case("auto") {
                    winfsp_host::find_free_drive_letter()?
                } else {
                    mountpoint
                };
                if service_account.is_none() {
                    eprintln!(
                        "winet4: mounting {} read-only at {} (Ctrl+C to unmount)...",
                        desc, mp
                    );
                    eprintln!("{MOUNT_PERMISSIONS}");
                }
                winfsp_host::run_winfsp_mount(
                    vol,
                    &mp,
                    sector_size,
                    !case_sensitive,
                    service_account.as_deref(),
                    debug,
                )
            }
            #[cfg(not(windows))]
            {
                let _ = (source, mountpoint, part, case_sensitive, service_account, debug);
                bail!("The 'mount' subcommand uses WinFsp and runs on Windows only. Use 'list', 'info', 'ls', or 'cat' on Linux.");
            }
        }
        Commands::Start {
            source,
            mountpoint,
            name,
        } => {
            #[cfg(windows)]
            {
                eprintln!("{MOUNT_PERMISSIONS}");
                let mp = winfsp_host::start_via_launcher(&name, &source, &mountpoint)?;
                println!(
                    "Mounted '{}' read-only at {} (instance '{}').",
                    source, mp, name
                );
                println!("Unmount later with: winet4 stop {}", name);
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = (source, mountpoint, name);
                bail!("start is only supported on Windows.");
            }
        }
        Commands::Stop { name } => {
            #[cfg(windows)]
            {
                winfsp_host::stop_via_launcher(&name)?;
                println!("Stopped mount instance '{}'.", name);
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = name;
                bail!("stop is only supported on Windows.");
            }
        }
        Commands::Status => {
            #[cfg(windows)]
            {
                let active = winfsp_host::list_via_launcher()?;
                if active.is_empty() {
                    println!("No active winet4 background mounts.");
                } else {
                    for inst in active {
                        println!("winet4  {}", inst);
                    }
                }
                Ok(())
            }
            #[cfg(not(windows))]
            {
                bail!("status is only supported on Windows.");
            }
        }
        Commands::InstallService => {
            #[cfg(windows)]
            {
                let exe = std::env::current_exe()?;
                winfsp_host::install_winfsp_service(&exe)?;
                println!("Registered winet4 with WinFsp.Launcher ({}).", exe.display());
                println!("Mount with Explorer visibility (run as Administrator / sudo):");
                println!("  .\\winet4.exe start <disk0pN|auto> L:");
                Ok(())
            }
            #[cfg(not(windows))]
            {
                bail!("install-service is only supported on Windows.");
            }
        }
        Commands::UninstallService => {
            #[cfg(windows)]
            {
                winfsp_host::uninstall_winfsp_service()?;
                println!("Removed winet4 from WinFsp.Launcher.");
                Ok(())
            }
            #[cfg(not(windows))]
            {
                bail!("uninstall-service is only supported on Windows.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_separates_the_windows_account_from_mount_arguments() {
        let user = r"WORKSTATION\Example User";
        let image = r"C:\Test Files\demo.img";
        let args = LAUNCHER_COMMAND.split_whitespace().map(|arg| match arg {
            "%U" => user,
            "%1" => image,
            "%2" => "L:",
            other => other,
        });
        let cli = Cli::try_parse_from(std::iter::once("winet4").chain(args)).unwrap();
        let Commands::Mount {
            service_account,
            source,
            mountpoint,
            ..
        } = cli.command else {
            panic!("Expected a service mount");
        };
        assert_eq!(service_account.as_deref(), Some(user));
        assert_eq!(source, image);
        assert_eq!(mountpoint, "L:");
        // Stale registrations must fail rather than assume a caller identity.
        assert!(Cli::try_parse_from(["winet4", "mount", "--service", image, "L:"]).is_err());
    }
}
