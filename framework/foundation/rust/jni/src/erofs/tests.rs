use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use tempfile::TempDir;

use super::{ErofsEntryType, ErofsError, NativeErofsArchive};

fn fixture_path(env_key: &str) -> PathBuf {
    let rel = std::env::var(env_key).unwrap_or_else(|e| panic!("missing env {env_key}: {e}"));
    PathBuf::from(rel)
}

fn open_sliced_fixture() -> (TempDir, std::sync::Arc<NativeErofsArchive>) {
    let erofs_bytes = fs::read(fixture_path("ASL_TEST_EROFS_IMG")).expect("read fixture .erofs");
    let dir = TempDir::new().expect("tempdir");
    let apk_path = dir.path().join("synthetic.apk");
    // Deliberately use a non-page-aligned offset (like a 4-byte-aligned ZIP_STORED APK entry).
    let prefix_len = 4096usize + 136;
    let mut container = vec![0xA5u8; prefix_len + erofs_bytes.len() + 512];
    container[prefix_len..prefix_len + erofs_bytes.len()].copy_from_slice(&erofs_bytes);
    fs::write(&apk_path, &container).expect("write container");

    let file = File::open(&apk_path).expect("open container");
    let archive = NativeErofsArchive::open_fd_slice(
        file.as_raw_fd(),
        prefix_len as u64,
        erofs_bytes.len() as u64,
    )
    .expect("open EROFS over FD slice");
    drop(file);
    (dir, archive)
}

#[test]
fn reads_inline_plain_empty_nested_and_symlink_entries() {
    let small_expected = fs::read(fixture_path("ASL_TEST_EROFS_SMALL")).expect("read small");
    let large_expected = fs::read(fixture_path("ASL_TEST_EROFS_LARGE")).expect("read large");
    let (dir, archive) = open_sliced_fixture();

    // Root directory listing is sorted and exposes files, dirs, and symlinks without '.'/'..'.
    let root_entries = archive.list_dir("/".into()).expect("list root");
    let root_names: Vec<&str> = root_entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        root_names,
        vec!["empty.bin", "large.bin", "links", "nested", "small.txt"]
    );
    assert_eq!(root_entries[0].entry_type, ErofsEntryType::File);
    assert_eq!(root_entries[0].size, 0);
    assert_eq!(root_entries[2].entry_type, ErofsEntryType::Directory);

    // FLAT_INLINE (< 16 KiB) file read.
    let small_stat = archive.stat("small.txt".into()).expect("stat small");
    assert_eq!(small_stat.entry_type, ErofsEntryType::File);
    assert_eq!(small_stat.size, small_expected.len() as u64);
    let small_file = archive.open_file("small.txt".into()).expect("open small");
    assert_eq!(small_file.size(), small_expected.len() as u64);
    let mut small_buf = vec![0u8; small_expected.len() + 16];
    let n = small_file.read_at(0, &mut small_buf).expect("read small");
    assert_eq!(n as usize, small_expected.len());
    assert_eq!(&small_buf[..n as usize], small_expected.as_slice());
    assert_eq!(
        small_file
            .read_at(small_file.size(), &mut small_buf)
            .unwrap(),
        0
    );

    // 0-byte file read and extract.
    let empty_file = archive.open_file("/empty.bin".into()).expect("open empty");
    assert_eq!(empty_file.size(), 0);
    assert_eq!(empty_file.read_at(0, &mut small_buf).unwrap(), 0);
    let empty_out = dir.path().join("empty.out");
    let empty_fd = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&empty_out)
        .expect("create empty.out");
    assert_eq!(empty_file.extract_to_fd(empty_fd.as_raw_fd()).unwrap(), 0);
    assert!(fs::read(&empty_out).unwrap().is_empty());

    // FLAT_PLAIN (> 16 KiB, spanning multiple 16 KiB EROFS blocks).
    let large_file = archive.open_file("large.bin".into()).expect("open large");
    assert_eq!(large_file.size(), large_expected.len() as u64);
    let slices = [
        (0usize, 97usize),
        (16_384 - 13, 64),
        (65_536 - 251, 35_000),
        (large_expected.len() - 77, 256),
        (large_expected.len(), 32),
    ];
    for (off, len) in slices {
        let mut buf = vec![0u8; len];
        let got = large_file.read_at(off as u64, &mut buf).expect("read_at") as usize;
        let end = (off + len).min(large_expected.len());
        let want = &large_expected[off.min(large_expected.len())..end];
        assert_eq!(got, want.len(), "off={off} len={len}");
        assert_eq!(&buf[..got], want, "off={off} len={len}");
    }

    // Nested directory & symlinks (relative file, relative dir, absolute file).
    let nested = archive
        .list_dir("links/to_nested/deep".into())
        .expect("list through dir symlink");
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].name, "note.txt");
    let via_rel = archive
        .open_file("links/to_small".into())
        .expect("open relative symlink");
    let mut rel_buf = vec![0u8; small_expected.len()];
    assert_eq!(
        via_rel.read_at(0, &mut rel_buf).unwrap() as usize,
        small_expected.len()
    );
    assert_eq!(rel_buf, small_expected);

    let via_abs = archive
        .open_file("links/abs_large".into())
        .expect("open absolute symlink");
    assert_eq!(via_abs.size(), large_expected.len() as u64);

    // list_dir reports Symlink entry_type without resolving target.
    let link_entries = archive.list_dir("links".into()).expect("list links");
    let to_small = link_entries
        .iter()
        .find(|e| e.name == "to_small")
        .expect("to_small entry");
    assert_eq!(to_small.entry_type, ErofsEntryType::Symlink);

    // extract_to_fd writes exact bytes.
    let extracted_path = dir.path().join("large.extracted");
    let extracted_fd = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&extracted_path)
        .expect("create extracted");
    let written = large_file
        .extract_to_fd(extracted_fd.as_raw_fd())
        .expect("extract_to_fd");
    assert_eq!(written, large_expected.len() as u64);
    assert_eq!(fs::read(&extracted_path).unwrap(), large_expected);
}

#[test]
fn rejects_missing_wrong_type_symlink_loops_and_corrupt_archives() {
    let (dir, archive) = open_sliced_fixture();

    assert!(matches!(
        archive.stat("does-not-exist".into()),
        Err(ErofsError::NotFound { .. })
    ));
    assert!(matches!(
        archive.open_file("links/dangling".into()),
        Err(ErofsError::NotFound { .. })
    ));
    assert!(matches!(
        archive.open_file("nested".into()),
        Err(ErofsError::NotAFile { .. })
    ));
    assert!(matches!(
        archive.list_dir("small.txt".into()),
        Err(ErofsError::NotADirectory { .. })
    ));
    assert!(matches!(
        archive.stat("small.txt/".into()),
        Err(ErofsError::NotADirectory { .. })
    ));
    assert!(matches!(
        archive.stat("small.txt/..".into()),
        Err(ErofsError::NotADirectory { .. })
    ));
    assert!(matches!(
        archive.stat("bad\0path".into()),
        Err(ErofsError::InvalidArgument { .. })
    ));
    assert!(matches!(
        archive.open_file("links/loop_a".into()),
        Err(ErofsError::Corrupt { .. })
    ));

    let small_file = archive.open_file("small.txt".into()).expect("open small");
    assert!(matches!(
        small_file.extract_to_fd(-1),
        Err(ErofsError::InvalidArgument { .. })
    ));

    // Negative FD and corrupt archive rejected on open.
    assert!(matches!(
        NativeErofsArchive::open_fd_slice(-1, 0, 2048),
        Err(ErofsError::InvalidArgument { .. })
    ));
    let corrupt_path = dir.path().join("corrupt.erofs");
    let mut f = File::create(&corrupt_path).expect("create corrupt");
    f.write_all(&[0x55u8; 2048]).expect("write corrupt");
    drop(f);
    let corrupt_fd = File::open(&corrupt_path).expect("open corrupt");
    assert!(matches!(
        NativeErofsArchive::open_fd_slice(corrupt_fd.as_raw_fd(), 0, 2048),
        Err(ErofsError::Corrupt { .. })
    ));
}
