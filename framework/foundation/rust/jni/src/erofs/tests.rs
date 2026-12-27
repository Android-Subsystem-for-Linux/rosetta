use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use erofs_rs::types::{MAGIC_NUMBER, SUPER_BLOCK_OFFSET, SuperBlock};
use tempfile::TempDir;

use super::{
    ErofsEntryType, ErofsError, ErofsFileExtent, NativeErofsArchive, SliceBacking,
    compute_flat_extent,
};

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

fn read_at_exact(file: &File, offset: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    file.read_exact_at(&mut buf, offset).expect("read_exact_at");
    buf
}

fn make_superblock(blk_size_bits: u8, meta_blk_addr: u32) -> SuperBlock {
    SuperBlock {
        magic: MAGIC_NUMBER,
        checksum: 0,
        feature_compat: 0,
        blk_size_bits,
        ext_slots: 0,
        root_nid: 0,
        inos: 1,
        epoch: 0,
        fixed_nsec: 0,
        blocks: 16,
        meta_blk_addr,
        xattr_blk_addr: 0,
        uuid: [0; 16],
        volume_name: [0; 16],
        feature_incompat: 0,
        compr_algs: 0,
        extra_devices: 0,
        devt_slot_off: 0,
        dir_blk_bits: 0,
        xattr_prefix_count: 0,
        xattr_prefix_start: 0,
        packed_nid: 0,
        xattr_filter_res: 0,
        ishare_xattr_prefix_id: 0,
        reserved: [0; 2],
        build_time: 0,
        root_nid_wide: 0,
        reserved2: 0,
    }
}

fn write_compact_inode(buf: &mut [u8], format: u16, xattr_count: u16, size: u32, raw_blkaddr: u32) {
    buf[0..2].copy_from_slice(&format.to_le_bytes());
    buf[2..4].copy_from_slice(&xattr_count.to_le_bytes());
    buf[4..6].copy_from_slice(&0o100644u16.to_le_bytes());
    buf[8..12].copy_from_slice(&size.to_le_bytes());
    buf[16..20].copy_from_slice(&raw_blkaddr.to_le_bytes());
}

fn write_extended_inode(
    buf: &mut [u8],
    format: u16,
    xattr_count: u16,
    size: u64,
    raw_blkaddr: u32,
    mtime_ns: u32,
) {
    buf[0..2].copy_from_slice(&format.to_le_bytes());
    buf[2..4].copy_from_slice(&xattr_count.to_le_bytes());
    buf[4..6].copy_from_slice(&0o100644u16.to_le_bytes());
    buf[8..16].copy_from_slice(&size.to_le_bytes());
    buf[16..20].copy_from_slice(&raw_blkaddr.to_le_bytes());
    // Populate mtime_ns at offset 40..44 so any wrong offset regression fails loudly.
    buf[40..44].copy_from_slice(&mtime_ns.to_le_bytes());
}

#[test]
fn flat_extent_matches_fixture_plain_inline_and_empty_entries() {
    let erofs_bytes = fs::read(fixture_path("ASL_TEST_EROFS_IMG")).expect("read fixture .erofs");
    let small_expected = fs::read(fixture_path("ASL_TEST_EROFS_SMALL")).expect("read small");
    let large_expected = fs::read(fixture_path("ASL_TEST_EROFS_LARGE")).expect("read large");
    let dir = TempDir::new().expect("tempdir");
    let apk_path = dir.path().join("synthetic.apk");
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
    .expect("open archive");

    let large_extent = archive
        .open_file("large.bin".into())
        .expect("open large")
        .flat_extent()
        .expect("large.bin must have flat_extent");
    assert_eq!(large_extent.length, large_expected.len() as u64);
    assert!(large_extent.offset >= prefix_len as u64);
    assert_eq!(
        read_at_exact(&file, large_extent.offset, large_extent.length as usize),
        large_expected
    );

    let small_extent = archive
        .open_file("small.txt".into())
        .expect("open small")
        .flat_extent()
        .expect("small.txt must have single-block FLAT_INLINE flat_extent");
    assert_eq!(small_extent.length, small_expected.len() as u64);
    assert_eq!(
        read_at_exact(&file, small_extent.offset, small_extent.length as usize),
        small_expected
    );

    assert!(
        archive
            .open_file("empty.bin".into())
            .expect("open empty")
            .flat_extent()
            .is_none()
    );
}

#[test]
fn flat_extent_covers_compact_extended_inline_xattr_hole_and_rejections() {
    let block_size = 16_384u64;
    let meta_blk_addr = 1u32;
    let base_offset = 4096u64 + 64;
    let slice_len = 8 * block_size;
    let mut img = vec![0u8; slice_len as usize];
    let meta_off = (meta_blk_addr as u64 * block_size) as usize;

    // nid 0: compact FLAT_PLAIN pointing to block 3.
    write_compact_inode(&mut img[meta_off..meta_off + 32], 0, 0, 20_000, 3);
    // nid 1: extended FLAT_PLAIN pointing to block 5 with distinct mtime_ns at offset 40.
    let ext_off = meta_off + 32;
    write_extended_inode(&mut img[ext_off..ext_off + 64], 1, 0, 18_000, 5, 99);
    // nid 3: compact single-block FLAT_INLINE with xattr_count=3 (xattr_size = 12 + 2*4 = 20).
    let inl_off = meta_off + 3 * 32;
    write_compact_inode(&mut img[inl_off..inl_off + 32], 2 << 1, 3, 256, 0);
    // nid 5: compact multi-block FLAT_INLINE (size >= block_size -> None).
    let multi_off = meta_off + 5 * 32;
    write_compact_inode(
        &mut img[multi_off..multi_off + 32],
        2 << 1,
        0,
        block_size as u32,
        0,
    );
    // nid 6: compact FLAT_PLAIN hole (raw_blkaddr == u32::MAX -> None).
    let hole_off = meta_off + 6 * 32;
    write_compact_inode(&mut img[hole_off..hole_off + 32], 0, 0, 4096, u32::MAX);
    // nid 7: compact chunked (layout == 4 -> None).
    let chunk_off = meta_off + 7 * 32;
    write_compact_inode(&mut img[chunk_off..chunk_off + 32], 4 << 1, 0, 4096, 0);
    // nid 8: compact wide nlink=1 flag (format & 0x10 != 0 -> None).
    let wide_compact_off = meta_off + 8 * 32;
    write_compact_inode(
        &mut img[wide_compact_off..wide_compact_off + 32],
        0x10,
        0,
        4096,
        2,
    );
    // nid 9: compact FLAT_PLAIN whose extent runs past slice_len -> None.
    let oob_off = meta_off + 9 * 32;
    write_compact_inode(&mut img[oob_off..oob_off + 32], 0, 0, 4096, 8);
    // nid 10: extended single-block FLAT_INLINE with xattr_count=1 (xattr_size = 12) and
    // raw_blkaddr = u32::MAX (unused for single-block inline tail).
    let ext_inl_off = meta_off + 10 * 32;
    write_extended_inode(
        &mut img[ext_inl_off..ext_inl_off + 64],
        1 | (2 << 1),
        1,
        100,
        u32::MAX,
        77,
    );

    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("synthetic.bin");
    let mut container = vec![0u8; base_offset as usize + img.len()];
    container[base_offset as usize..].copy_from_slice(&img);
    // Place superblock bytes at SUPER_BLOCK_OFFSET for completeness.
    let sb = make_superblock(14, meta_blk_addr);
    container[base_offset as usize + SUPER_BLOCK_OFFSET as usize..][..4]
        .copy_from_slice(&MAGIC_NUMBER.to_le_bytes());
    fs::write(&path, &container).expect("write synthetic container");

    let file = File::open(&path).expect("open synthetic");
    let slice = SliceBacking {
        fd: file.try_clone().expect("clone fd").into(),
        base_offset,
        length: slice_len,
    };

    assert_eq!(
        compute_flat_extent(&slice, &sb, 0, 20_000),
        Some(ErofsFileExtent {
            offset: base_offset + 3 * block_size,
            length: 20_000,
        })
    );
    assert_eq!(
        compute_flat_extent(&slice, &sb, 1, 18_000),
        Some(ErofsFileExtent {
            offset: base_offset + 5 * block_size,
            length: 18_000,
        })
    );
    assert_eq!(
        compute_flat_extent(&slice, &sb, 3, 256),
        Some(ErofsFileExtent {
            offset: base_offset + inl_off as u64 + 32 + 20,
            length: 256,
        })
    );
    assert_eq!(
        compute_flat_extent(&slice, &sb, 10, 100),
        Some(ErofsFileExtent {
            offset: base_offset + ext_inl_off as u64 + 64 + 12,
            length: 100,
        })
    );
    assert_eq!(compute_flat_extent(&slice, &sb, 5, block_size), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 6, 4096), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 7, 4096), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 8, 4096), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 9, 4096), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 0, 0), None);
    assert_eq!(compute_flat_extent(&slice, &sb, 1u64 << 63, 4096), None);

    let mut sb_48bit = sb;
    sb_48bit.feature_incompat = 0x80;
    assert_eq!(compute_flat_extent(&slice, &sb_48bit, 0, 20_000), None);

    let mut sb_multidev = sb;
    sb_multidev.feature_incompat = 0x08;
    sb_multidev.extra_devices = 1;
    assert_eq!(compute_flat_extent(&slice, &sb_multidev, 0, 20_000), None);
}
