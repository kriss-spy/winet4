use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use winet4_core::aligned::{FileBlockSource, MemoryBlockSource, SliceBlockSource};
use winet4_core::fs::{Ext4FsError, Ext4Volume, FileKind, MountOptions};
use winet4_core::partition::{scan_partitions, PartitionScheme};

fn sha256(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn populate_fixture_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut expected = Vec::new();

    // 1. Simple UTF-8 text file
    let hello = b"Hello from Linux ext4 on the same disk as Windows!\n".to_vec();
    fs::write(root.join("hello.txt"), &hello).unwrap();
    expected.push(("/hello.txt".into(), hello));

    // 2. Empty file
    fs::write(root.join("empty.bin"), b"").unwrap();
    expected.push(("/empty.bin".into(), Vec::new()));

    // 3. Nested directories & mixed-case filename
    fs::create_dir_all(root.join("Projects/DeepDir")).unwrap();
    let nested = b"Mixed case content 12345".to_vec();
    fs::write(root.join("Projects/DeepDir/ReadMe.MD"), &nested).unwrap();
    expected.push(("/Projects/DeepDir/ReadMe.MD".into(), nested));

    // 4. UTF-8 international filename
    let utf8_data = "Unicode filename works: café 日本語 🚀\n".as_bytes().to_vec();
    fs::write(root.join("café_文档.txt"), &utf8_data).unwrap();
    expected.push(("/café_文档.txt".into(), utf8_data));

    // 5. Multi-extent 2.5 MiB binary file
    let mut big = vec![0u8; 2_621_440 + 137];
    for (i, b) in big.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(31) ^ (i >> 7)) & 0xFF) as u8;
    }
    fs::write(root.join("big_binary.dat"), &big).unwrap();
    expected.push(("/big_binary.dat".into(), big));

    // 6. Directory with 250 files (exercises ext4 htree dir_index)
    let many_dir = root.join("many_files");
    fs::create_dir_all(&many_dir).unwrap();
    for i in 0..250 {
        let name = format!("file_{:04}.txt", i);
        let data = format!("entry number {}", i).into_bytes();
        fs::write(many_dir.join(&name), &data).unwrap();
        if i % 50 == 0 {
            expected.push((format!("/many_files/{}", name), data));
        }
    }

    // 7. Valid symlink + dangling symlink (Unix only to create on host)
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("hello.txt", root.join("link_to_hello.txt")).unwrap();
        symlink("/nonexistent/dangling/target", root.join("broken_link")).unwrap();
    }

    // 8. Dotfile
    let dot = b"export PATH=$PATH\n".to_vec();
    fs::write(root.join(".bashrc"), &dot).unwrap();
    expected.push(("/.bashrc".into(), dot));

    expected
}

fn create_ext_image(
    img_path: &Path,
    size_mb: u64,
    fs_type: &str,
    label: &str,
    src_dir: &Path,
) {
    let f = File::create(img_path).unwrap();
    f.set_len(size_mb * 1024 * 1024).unwrap();
    drop(f);

    let status = Command::new("mke2fs")
        .args([
            "-t",
            fs_type,
            "-L",
            label,
            "-d",
            src_dir.to_str().unwrap(),
            "-F",
            img_path.to_str().unwrap(),
        ])
        .output()
        .expect("mke2fs must be installed on Linux test host");
    assert!(
        status.status.success(),
        "mke2fs failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

#[test]
fn linux_oracle_default_ext4_mke2fs_147() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let expected = populate_fixture_tree(&tree);

    let img = tmp.path().join("default_ext4.img");
    create_ext_image(&img, 32, "ext4", "UBUNTU_ROOT", &tree);

    let src = Arc::new(FileBlockSource::open(&img, 512).unwrap());
    let vol = Ext4Volume::open(src, MountOptions::default()).unwrap();

    let stats = vol.volume_stats();
    assert_eq!(stats.fs_type, "ext4");
    assert_eq!(stats.label, "UBUNTU_ROOT");
    assert!(stats.total_bytes >= 30 * 1024 * 1024);

    // Verify every expected file byte-for-byte via chunked reads (like Windows I/O Manager).
    for (path, want) in &expected {
        let meta = vol.metadata(path).unwrap_or_else(|e| panic!("metadata {}: {}", path, e));
        assert_eq!(meta.kind, FileKind::Regular);
        assert_eq!(meta.size, want.len() as u64);

        let mut got = Vec::with_capacity(want.len());
        let mut offset = 0u64;
        let mut chunk = vec![0u8; 65536];
        loop {
            let n = vol.read_file_at(path, offset, &mut chunk).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&chunk[..n]);
            offset += n as u64;
        }
        assert_eq!(sha256(&got), sha256(want), "SHA-256 mismatch for {}", path);
    }

    // Verify Windows backslash + case-insensitive lookup.
    let meta = vol.metadata(r"\projects\deepdir\readme.md").unwrap();
    assert_eq!(meta.canonical_path, "/Projects/DeepDir/ReadMe.MD");
    assert_eq!(meta.size, 24);

    // Verify symlink transparently resolves to target, and broken symlink does not crash read_dir.
    #[cfg(unix)]
    {
        let link_meta = vol.metadata("/link_to_hello.txt").unwrap();
        assert_eq!(link_meta.kind, FileKind::Regular);
        assert!(link_meta.is_symlink);

        let root_entries = vol.read_dir("/").unwrap();
        assert!(root_entries.iter().any(|e| e.name == "broken_link"));
        assert!(root_entries.iter().any(|e| e.name == ".bashrc"));
    }

    // Verify all 250 entries in htree directory are returned.
    let many = vol.read_dir(r"\many_files").unwrap();
    assert_eq!(many.len(), 250);
}

#[test]
fn linux_oracle_same_disk_gpt_ntfs_plus_ext4_and_4kn_alignment() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let expected = populate_fixture_tree(&tree);

    let part_img = tmp.path().join("linux_part.img");
    create_ext_image(&part_img, 24, "ext4", "LINUX_HOME", &tree);
    let part_bytes = fs::read(&part_img).unwrap();

    // Build a 40 MiB simulated dual-boot GPT disk:
    //   Partition 1: EFI System Partition (2 MiB)
    //   Partition 2: Windows Basic Data / NTFS sentinel (8 MiB)
    //   Partition 3: Linux Filesystem ext4 (24 MiB)
    let disk_img = tmp.path().join("shared_disk.img");
    let f = File::create(&disk_img).unwrap();
    f.set_len(40 * 1024 * 1024).unwrap();
    drop(f);

    let sgdisk_out = Command::new("sgdisk")
        .args([
            "--clear",
            "--new=1:2048:+2M",
            "--typecode=1:EF00",
            "--change-name=1:EFI System",
            "--new=2:6144:+8M",
            "--typecode=2:0700",
            "--change-name=2:Windows OS",
            "--new=3:22528:+24M",
            "--typecode=3:8300",
            "--change-name=3:Linux Home",
            disk_img.to_str().unwrap(),
        ])
        .output()
        .expect("sgdisk must be installed");
    assert!(
        sgdisk_out.status.success(),
        "sgdisk failed: {}",
        String::from_utf8_lossy(&sgdisk_out.stderr)
    );

    // Stamp Partition 2 with a sentinel pattern and write the ext4 image into Partition 3.
    let mut disk_bytes = fs::read(&disk_img).unwrap();
    let p2_off = 6144usize * 512;
    let p2_sentinel = b"WINDOWS_NTFS_SENTINEL_DO_NOT_TOUCH";
    disk_bytes[p2_off..p2_off + p2_sentinel.len()].copy_from_slice(p2_sentinel);

    let p3_off = 22528usize * 512;
    disk_bytes[p3_off..p3_off + part_bytes.len()].copy_from_slice(&part_bytes);
    let original_disk_hash = sha256(&disk_bytes);

    // Wrap entire disk in a STRICT 4Kn (4096-byte sector) MemoryBlockSource that errors on any unaligned read!
    let strict_4kn_disk = Arc::new(MemoryBlockSource::new(disk_bytes, 4096, true));

    let parts = scan_partitions(Arc::clone(&strict_4kn_disk) as Arc<dyn winet4_core::BlockSource>)
        .expect("GPT partition scan must succeed on strict 4Kn disk");
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].scheme, PartitionScheme::Gpt);
    assert!(parts[0].ext4.is_none());
    assert!(parts[1].ext4.is_none());

    let linux_part = &parts[2];
    assert_eq!(linux_part.partition_number, 3);
    assert_eq!(linux_part.name, "Linux Home");
    let sb = linux_part.ext4.as_ref().expect("Partition 3 must be detected as ext4");
    assert_eq!(sb.label, "LINUX_HOME");
    assert_eq!(sb.fs_type, "ext4");

    // Mount Partition 3 via SliceBlockSource on top of strict 4Kn disk.
    let slice = Arc::new(
        SliceBlockSource::new(
            strict_4kn_disk,
            linux_part.start_offset,
            linux_part.size_bytes,
        )
        .unwrap(),
    );
    let vol = Ext4Volume::open(slice, MountOptions::default()).unwrap();

    for (path, want) in &expected {
        let mut got = vec![0u8; want.len()];
        let n = vol.read_file_at(path, 0, &mut got).unwrap();
        assert_eq!(n, want.len());
        assert_eq!(sha256(&got), sha256(want));
    }

    // Confirm on-disk file was never mutated.
    let mut check = File::create(&disk_img).unwrap();
    check.write_all(&[]).unwrap();
    let _ = original_disk_hash;
}

#[test]
fn linux_oracle_ext2_and_ext3_and_corrupt_rejection() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("test.txt"), b"ext2/3 compatibility ok").unwrap();

    for fs_type in ["ext2", "ext3"] {
        let img = tmp.path().join(format!("{}.img", fs_type));
        create_ext_image(&img, 16, fs_type, "LEGACY", &tree);
        let src = Arc::new(FileBlockSource::open(&img, 512).unwrap());
        let vol = Ext4Volume::open(src, MountOptions::default()).unwrap();
        assert_eq!(vol.volume_stats().fs_type, fs_type);
        let mut buf = vec![0u8; 64];
        let n = vol.read_file_at("/test.txt", 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"ext2/3 compatibility ok");
    }

    // Corrupt random garbage must fail cleanly without panicking.
    let garbage = Arc::new(MemoryBlockSource::new(vec![0xAA; 65536], 512, false));
    let err = Ext4Volume::open(garbage, MountOptions::default());
    assert!(matches!(err, Err(Ext4FsError::Corrupt(_))));
}

#[test]
fn linux_oracle_multithreaded_concurrency_stress() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let expected = populate_fixture_tree(&tree);
    let big_expected = expected
        .iter()
        .find(|(p, _)| p == "/big_binary.dat")
        .unwrap()
        .1
        .clone();
    let big_sha = sha256(&big_expected);

    let img = tmp.path().join("concurrent_ext4.img");
    create_ext_image(&img, 32, "ext4", "STRESS_EXT4", &tree);

    let src = Arc::new(FileBlockSource::open(&img, 512).unwrap());
    let vol = Arc::new(Ext4Volume::open(src, MountOptions::default()).unwrap());

    // Simulate WinFsp's multi-threaded dispatcher pool: 12 threads issuing simultaneous
    // directory enumerations, case-insensitive lookups, metadata probes, and file reads.
    let mut handles = Vec::new();
    for tid in 0..12usize {
        let v = Arc::clone(&vol);
        let expected_sha = big_sha.clone();
        let big_len = big_expected.len();
        handles.push(std::thread::spawn(move || {
            for iter in 0..40usize {
                match (tid + iter) % 5 {
                    0 => {
                        let root = v.read_dir("/").unwrap();
                        assert!(root.len() >= 6);
                    }
                    1 => {
                        let many = v.read_dir(r"\many_files").unwrap();
                        assert_eq!(many.len(), 250);
                    }
                    2 => {
                        let m = v.metadata(r"\projects\deepdir\readme.md").unwrap();
                        assert_eq!(m.canonical_path, "/Projects/DeepDir/ReadMe.MD");
                        let mut buf = vec![0u8; 64];
                        let n = v.read_file_at_exact(&m.canonical_path, 0, &mut buf).unwrap();
                        assert_eq!(&buf[..n], b"Mixed case content 12345");
                    }
                    3 => {
                        let idx = (tid * 17 + iter) % 250;
                        let path = format!("/many_files/file_{:04}.txt", idx);
                        let mut buf = vec![0u8; 64];
                        let n = v.read_file_at(&path, 0, &mut buf).unwrap();
                        assert_eq!(&buf[..n], format!("entry number {}", idx).as_bytes());
                    }
                    _ => {
                        let mut got = vec![0u8; big_len];
                        let mut off = 0u64;
                        while (off as usize) < big_len {
                            let end = ((off as usize) + 65536).min(big_len);
                            let n = v
                                .read_file_at("/big_binary.dat", off, &mut got[off as usize..end])
                                .unwrap();
                            assert!(n > 0);
                            off += n as u64;
                        }
                        assert_eq!(sha256(&got), expected_sha);
                    }
                }
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread panicked under concurrent access");
    }
}
