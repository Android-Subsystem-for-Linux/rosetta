//! Unit tests for vendor-neutral `.tar.zst` virtual directory matching, zero-decompression
//! metadata queries, on-demand single-entry `memfd` streaming, and read-only sealing.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, OwnedFd},
    process::{Command, Stdio},
    sync::Arc,
};

use asl_bhook::{AccessDecision, OpenDecision, PosixFileInterceptor, StatDecision};
use tar::{Builder, EntryType, Header};

use super::ShortTempDir;
use crate::virtual_dir::{VirtualDirEntry, VirtualDirTable, VirtualTarZstMountSpec};

fn compress_zstd(raw: &[u8], args: &[&str]) -> Vec<u8> {
    let zstd_cli = std::env::var("ZSTD_CLI").expect("ZSTD_CLI env set by Bazel");
    let mut child = Command::new(&zstd_cli)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zstd_cli");
    let mut stdin = child.stdin.take().unwrap();
    let owned = raw.to_vec();
    let writer = std::thread::spawn(move || {
        stdin.write_all(&owned).unwrap();
    });
    let output = child.wait_with_output().expect("wait zstd_cli");
    writer.join().unwrap();
    assert!(
        output.status.success(),
        "zstd_cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn build_ustar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    for &(name, body) in entries {
        let mut header = Header::new_ustar();
        header.set_entry_type(EntryType::Regular);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        let name_bytes = name.as_bytes();
        header.as_ustar_mut().unwrap().name[..name_bytes.len()].copy_from_slice(name_bytes);
        header.set_cksum();
        builder.append(&header, body).unwrap();
    }
    builder.into_inner().unwrap()
}

fn write_temp_file(dir: &ShortTempDir, name: &str, bytes: &[u8]) -> OwnedFd {
    let path = dir.path().join(name);
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&path)
        .expect("create temp archive");
    f.write_all(bytes).expect("write temp archive");
    f.flush().expect("flush temp archive");
    OwnedFd::from(f)
}

#[test]
fn stat_and_access_handle_directory_whitelist_and_non_whitelist_without_decompressing() {
    let tmp = ShortTempDir::new("vdir-meta");
    // Intentionally corrupt archive payload to prove stat/access/ENOENT never touch Zstd.
    let fd = write_temp_file(&tmp, "corrupt.tar.zst", b"NOT_A_VALID_ZSTD_FRAME");

    let table = VirtualDirTable::new(false);
    let mount_id = table
        .mount(VirtualTarZstMountSpec {
            mount_prefix: "/__virtual_test__/".to_owned(),
            archive_fd: fd,
            archive_offset: 0,
            archive_length: 22,
            zstd_window_log_max: 25,
            caller_lib_prefixes: vec!["libcaller.so".to_owned()],
            entries: vec![
                VirtualDirEntry {
                    name: "entry_a.so".to_owned(),
                    uncompressed_size: 123_456,
                },
                VirtualDirEntry {
                    name: "entry_b.so".to_owned(),
                    uncompressed_size: 789,
                },
            ],
        })
        .expect("mount virtual dir");

    // Non-matching paths and prefix-collision paths pass straight through.
    assert!(matches!(
        table.on_stat("/vendor/dsp/cdsp/fastrpc_shell_3"),
        StatDecision::PassThrough
    ));
    assert!(matches!(
        table.on_stat("/__virtual_test___other/entry_a.so"),
        StatDecision::PassThrough
    ));
    assert!(matches!(
        table.on_access("/__virtual_test___other/entry_a.so", libc::R_OK),
        AccessDecision::PassThrough
    ));

    // Directory stat (with and without trailing slashes) returns S_IFDIR | 0555.
    for dir_path in [
        "/__virtual_test__",
        "/__virtual_test__/",
        "/__virtual_test__///",
    ] {
        match table.on_stat(dir_path) {
            StatDecision::Entry { mode, size, ino } => {
                assert_eq!(mode, 0o040_555);
                assert_eq!(size, 0);
                assert_ne!(ino, 0);
            }
            other => panic!("unexpected stat for {dir_path}: {}", stat_label(&other)),
        }
        assert!(matches!(
            table.on_access(dir_path, libc::F_OK),
            AccessDecision::Ok
        ));
        assert!(matches!(
            table.on_access(dir_path, libc::R_OK | libc::X_OK),
            AccessDecision::Ok
        ));
        assert!(matches!(
            table.on_access(dir_path, libc::W_OK),
            AccessDecision::Err(libc::EACCES)
        ));
        assert!(matches!(
            table.on_open(dir_path, true, false, false),
            OpenDecision::Err(libc::EISDIR)
        ));
    }

    // Whitelisted file stat/access succeeds zero-decompression with exact manifest size.
    match table.on_stat("/__virtual_test__/entry_a.so") {
        StatDecision::Entry { mode, size, ino } => {
            assert_eq!(mode, 0o100_444);
            assert_eq!(size, 123_456);
            assert_ne!(ino, 0);
        }
        other => panic!("unexpected stat: {}", stat_label(&other)),
    }
    assert!(matches!(
        table.on_access("/__virtual_test__/entry_a.so", libc::F_OK | libc::R_OK),
        AccessDecision::Ok
    ));
    assert!(matches!(
        table.on_access("/__virtual_test__/entry_a.so", libc::W_OK),
        AccessDecision::Err(libc::EACCES)
    ));
    assert!(matches!(
        table.on_access("/__virtual_test__/entry_a.so", libc::X_OK),
        AccessDecision::Err(libc::EACCES)
    ));

    // Non-whitelisted files, traversal, and nested paths fail instantly with ENOENT.
    for missing in [
        "/__virtual_test__/fastrpc_shell_unsigned_3",
        "/__virtual_test__/../etc/passwd",
        "/__virtual_test__/sub/entry_a.so",
        "/__virtual_test__/entry_a.so/",
        "/__virtual_test__/..",
    ] {
        assert!(matches!(
            table.on_stat(missing),
            StatDecision::Err(libc::ENOENT)
        ));
        assert!(matches!(
            table.on_access(missing, libc::F_OK),
            AccessDecision::Err(libc::ENOENT)
        ));
        assert!(matches!(
            table.on_open(missing, true, false, false),
            OpenDecision::Err(libc::ENOENT)
        ));
    }

    // Write modes fail with EROFS; O_DIRECTORY on a regular file fails with ENOTDIR.
    assert!(matches!(
        table.on_open("/__virtual_test__/entry_a.so", false, false, false),
        OpenDecision::Err(libc::EROFS)
    ));
    assert!(matches!(
        table.on_open("/__virtual_test__/entry_a.so", true, false, true),
        OpenDecision::Err(libc::ENOTDIR)
    ));

    // Unmounting clears the prefix so future calls pass through.
    table.unmount(mount_id);
    assert_eq!(table.mount_count(), 0);
    assert!(matches!(
        table.on_stat("/__virtual_test__/entry_a.so"),
        StatDecision::PassThrough
    ));
}

#[test]
fn open_streams_single_entry_from_offset_slice_with_long25_and_seals_memfd() {
    let tmp = ShortTempDir::new("vdir-open");
    let first_body = vec![0x5Au8; 192 * 1024];
    let mut target_body = vec![0u8; 256 * 1024];
    for (idx, byte) in target_body.iter_mut().enumerate() {
        *byte = ((idx.wrapping_mul(31) ^ (idx >> 5)) & 0xff) as u8;
    }
    let last_body = b"trailing-entry-bytes".to_vec();

    let tar_bytes = build_ustar(&[
        ("first.so", &first_body),
        ("./target.so", &target_body),
        ("last.so", &last_body),
    ]);
    let compressed = compress_zstd(&tar_bytes, &["-3", "--long=25", "-c"]);

    // Embed inside a fake APK-like file at a non-zero offset with trailing bytes.
    const SLICE_OFFSET: u64 = 4096;
    let mut container = vec![0xAAu8; SLICE_OFFSET as usize];
    container.extend_from_slice(&compressed);
    container.extend_from_slice(&[0xBBu8; 512]);
    let fd = write_temp_file(&tmp, "fake_split.apk", &container);

    let table = Arc::new(VirtualDirTable::new(false));
    table
        .mount(VirtualTarZstMountSpec {
            mount_prefix: "/__virtual_skel__".to_owned(),
            archive_fd: fd,
            archive_offset: SLICE_OFFSET,
            archive_length: compressed.len() as u64,
            zstd_window_log_max: 25,
            caller_lib_prefixes: vec!["libcdsprpc.so".to_owned(), "libQnn".to_owned()],
            entries: vec![
                VirtualDirEntry {
                    name: "first.so".to_owned(),
                    uncompressed_size: first_body.len() as u64,
                },
                VirtualDirEntry {
                    name: "target.so".to_owned(),
                    uncompressed_size: target_body.len() as u64,
                },
                VirtualDirEntry {
                    name: "last.so".to_owned(),
                    uncompressed_size: last_body.len() as u64,
                },
            ],
        })
        .expect("mount sliced tar.zst");

    // Concurrent opens on the shared archive FD via pread must succeed independently.
    let expected = Arc::new(target_body);
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let t = Arc::clone(&table);
            let exp = Arc::clone(&expected);
            let cloexec = i % 2 == 0;
            std::thread::spawn(move || {
                let fd = match t.on_open("/__virtual_skel__/target.so", true, cloexec, false) {
                    OpenDecision::Fd(fd) => fd,
                    OpenDecision::Err(e) => panic!("open failed with errno={e}"),
                    OpenDecision::PassThrough => panic!("unexpected passthrough"),
                };
                let fd_flags = rustix::io::fcntl_getfd(fd.as_fd()).expect("F_GETFD");
                assert_eq!(
                    fd_flags.contains(rustix::io::FdFlags::CLOEXEC),
                    cloexec,
                    "CLOEXEC mismatch for thread {i}"
                );

                let mut file = File::from(fd);
                assert_eq!(file.stream_position().unwrap(), 0);
                let mut restored = Vec::new();
                file.read_to_end(&mut restored).expect("read memfd");
                assert_eq!(restored, *exp);

                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    let write_err = file
                        .write(b"x")
                        .expect_err("sealed memfd must reject write");
                    assert_eq!(write_err.raw_os_error(), Some(libc::EPERM));
                    let trunc_err = file
                        .set_len(0)
                        .expect_err("sealed memfd must reject ftruncate");
                    assert_eq!(trunc_err.raw_os_error(), Some(libc::EPERM));
                }

                // Re-seek and verify read still works after failed write attempts.
                file.seek(SeekFrom::Start(0)).unwrap();
                let mut prefix = [0u8; 16];
                file.read_exact(&mut prefix).unwrap();
                assert_eq!(&prefix, &exp[..16]);
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    table.unmount_all();
    assert_eq!(table.mount_count(), 0);
}

#[test]
fn rejects_manifest_size_mismatch_missing_member_and_overlapping_mounts() {
    let tmp = ShortTempDir::new("vdir-err");
    let tar_bytes = build_ustar(&[("real.so", b"exact-ten!")]);
    let compressed = compress_zstd(&tar_bytes, &["-3", "--zstd=wlog=18", "-c"]);

    let fd1 = write_temp_file(&tmp, "a.tar.zst", &compressed);
    let fd2 = write_temp_file(&tmp, "b.tar.zst", &compressed);
    let table = VirtualDirTable::new(false);

    table
        .mount(VirtualTarZstMountSpec {
            mount_prefix: "/__vdir_err__".to_owned(),
            archive_fd: fd1,
            archive_offset: 0,
            archive_length: compressed.len() as u64,
            zstd_window_log_max: 20,
            caller_lib_prefixes: vec!["liba.so".to_owned()],
            entries: vec![
                VirtualDirEntry {
                    name: "real.so".to_owned(),
                    uncompressed_size: 999, // intentionally mismatched
                },
                VirtualDirEntry {
                    name: "ghost.so".to_owned(),
                    uncompressed_size: 10, // absent from tar
                },
            ],
        })
        .expect("mount");

    assert!(matches!(
        table.on_open("/__vdir_err__/real.so", true, false, false),
        OpenDecision::Err(libc::EIO)
    ));
    assert!(matches!(
        table.on_open("/__vdir_err__/ghost.so", true, false, false),
        OpenDecision::Err(libc::ENOENT)
    ));

    // Overlapping descendant prefix must be rejected.
    assert!(
        table
            .mount(VirtualTarZstMountSpec {
                mount_prefix: "/__vdir_err__/nested".to_owned(),
                archive_fd: fd2,
                archive_offset: 0,
                archive_length: compressed.len() as u64,
                zstd_window_log_max: 20,
                caller_lib_prefixes: vec!["libb.so".to_owned()],
                entries: vec![VirtualDirEntry {
                    name: "real.so".to_owned(),
                    uncompressed_size: 10,
                }],
            })
            .is_err()
    );
}

fn stat_label(decision: &StatDecision) -> &'static str {
    match decision {
        StatDecision::PassThrough => "PassThrough",
        StatDecision::Entry { .. } => "Entry",
        StatDecision::Err(_) => "Err",
    }
}
