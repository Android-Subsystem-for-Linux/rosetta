//! Deterministic offline Zstd Seekable Format packer.

use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use asl_zstd::FrameCompressor;
use asl_zstd::seekable::{MAX_FRAME_DECOMPRESSED_BYTES, SeekFrameEntry, SeekTable};

const DEFAULT_FRAME_SIZE: usize = 128 * 1024;
const DEFAULT_LEVEL: i32 = 19;
const MAX_WORKERS: usize = 16;

struct Config {
    input: PathBuf,
    output: PathBuf,
    frame_size: usize,
    level: i32,
}

fn parse_args<I>(args: I) -> Result<Config, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _program = iter.next();
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut frame_size = DEFAULT_FRAME_SIZE;
    let mut level = DEFAULT_LEVEL;

    while let Some(flag) = iter.next() {
        let value = iter
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--input" => input = Some(PathBuf::from(value)),
            "--output" => output = Some(PathBuf::from(value)),
            "--frame-size" => {
                frame_size = value
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --frame-size {value:?}: {e}"))?;
            }
            "--level" => {
                level = value
                    .parse::<i32>()
                    .map_err(|e| format!("invalid --level {value:?}: {e}"))?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let input = input.ok_or_else(|| "missing required --input".to_string())?;
    let output = output.ok_or_else(|| "missing required --output".to_string())?;
    if frame_size == 0 || frame_size > MAX_FRAME_DECOMPRESSED_BYTES as usize {
        return Err(format!(
            "--frame-size {frame_size} out of range 1..={MAX_FRAME_DECOMPRESSED_BYTES}"
        ));
    }
    if !(1..=22).contains(&level) {
        return Err(format!("--level {level} out of range 1..=22"));
    }
    Ok(Config {
        input,
        output,
        frame_size,
        level,
    })
}

struct CompressedFrame {
    index: usize,
    bytes: Vec<u8>,
    raw_len: u32,
}

fn compress_frames_parallel(
    raw: &[u8],
    frame_size: usize,
    level: i32,
) -> Result<Vec<(Vec<u8>, u32)>, String> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let chunks: Vec<&[u8]> = raw.chunks(frame_size).collect();
    let total = chunks.len();
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(total)
        .min(MAX_WORKERS);

    let next_idx = AtomicUsize::new(0);
    let mut per_worker: Vec<Result<Vec<CompressedFrame>, String>> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let chunks = &chunks;
                let next_idx = &next_idx;
                scope.spawn(move || -> Result<Vec<CompressedFrame>, String> {
                    let mut comp = FrameCompressor::new(level)
                        .map_err(|e| format!("init FrameCompressor(level={level}): {e}"))?;
                    let mut local = Vec::new();
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let chunk = chunks[idx];
                        let mut out = Vec::new();
                        comp.compress_into(chunk, &mut out)
                            .map_err(|e| format!("compress frame {idx}: {e}"))?;
                        let raw_len = u32::try_from(chunk.len())
                            .map_err(|_| format!("frame {idx} size exceeds u32"))?;
                        local.push(CompressedFrame {
                            index: idx,
                            bytes: out,
                            raw_len,
                        });
                    }
                    Ok(local)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .map_err(|_| "compression worker thread panicked".to_string())?
            })
            .collect()
    });

    let mut ordered: Vec<Option<(Vec<u8>, u32)>> = vec![None; total];
    for batch in per_worker.drain(..) {
        for frame in batch? {
            ordered[frame.index] = Some((frame.bytes, frame.raw_len));
        }
    }
    ordered
        .into_iter()
        .enumerate()
        .map(|(idx, slot)| slot.ok_or_else(|| format!("missing compressed frame {idx}")))
        .collect()
}

fn pack_file(cfg: &Config) -> Result<(), String> {
    let raw =
        fs::read(&cfg.input).map_err(|e| format!("read input {}: {e}", cfg.input.display()))?;
    let frames = compress_frames_parallel(&raw, cfg.frame_size, cfg.level)?;
    let mut entries = Vec::with_capacity(frames.len());
    for (idx, (bytes, raw_len)) in frames.iter().enumerate() {
        let comp_len = u32::try_from(bytes.len())
            .map_err(|_| format!("compressed frame {idx} exceeds u32"))?;
        entries.push(SeekFrameEntry {
            compressed_size: comp_len,
            decompressed_size: *raw_len,
        });
    }
    let seek_table = SeekTable::encode_skippable_frame(&entries)
        .map_err(|e| format!("encode seek table: {e}"))?;

    if let Some(parent) = cfg.output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create output dir {}: {e}", parent.display()))?;
    }

    let write_res = write_archive(&cfg.output, &frames, &seek_table);
    if write_res.is_err() {
        let _ = fs::remove_file(&cfg.output);
    }
    write_res
}

fn write_archive(
    out_path: &Path,
    frames: &[(Vec<u8>, u32)],
    seek_table: &[u8],
) -> Result<(), String> {
    let file =
        File::create(out_path).map_err(|e| format!("create output {}: {e}", out_path.display()))?;
    let mut writer = BufWriter::new(file);
    for (idx, (bytes, _)) in frames.iter().enumerate() {
        writer
            .write_all(bytes)
            .map_err(|e| format!("write frame {idx} to {}: {e}", out_path.display()))?;
    }
    writer
        .write_all(seek_table)
        .map_err(|e| format!("write seek table to {}: {e}", out_path.display()))?;
    writer
        .flush()
        .map_err(|e| format!("flush {}: {e}", out_path.display()))?;
    Ok(())
}

fn main() -> ExitCode {
    let cfg = match parse_args(env::args()) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("zstd-seekable: {err}");
            return ExitCode::from(2);
        }
    };
    if let Err(err) = pack_file(&cfg) {
        eprintln!("zstd-seekable: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use asl_zstd::FrameDecompressor;
    use asl_zstd::seekable::{FOOTER_LEN, SeekTableFooter};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "zstd-seekable-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn packs_deterministically_and_round_trips_empty_and_multiframe() {
        let dir = unique_temp_dir("roundtrip");
        let mut big = Vec::with_capacity(512 * 1024 + 777);
        for i in 0..(big.capacity() / 4) as u32 {
            big.extend_from_slice(&i.wrapping_mul(1103515245).to_le_bytes());
        }

        for (tag, payload) in [("empty", Vec::new()), ("multi", big)] {
            let input = dir.join(format!("{tag}.bin"));
            let out1 = dir.join(format!("{tag}.1.zst"));
            let out2 = dir.join(format!("{tag}.2.zst"));
            fs::write(&input, &payload).unwrap();

            for out in [&out1, &out2] {
                pack_file(&Config {
                    input: input.clone(),
                    output: out.clone(),
                    frame_size: 64 * 1024,
                    level: 5,
                })
                .unwrap();
            }

            let bytes1 = fs::read(&out1).unwrap();
            let bytes2 = fs::read(&out2).unwrap();
            assert_eq!(bytes1, bytes2, "seekable output must be deterministic");

            let footer = SeekTableFooter::parse(
                bytes1[bytes1.len() - FOOTER_LEN..].try_into().unwrap(),
                bytes1.len() as u64,
            )
            .unwrap();
            let table = SeekTable::parse_skippable_frame(
                footer,
                &bytes1[footer.skippable_offset as usize..],
            )
            .unwrap();
            assert_eq!(table.uncompressed_size(), payload.len() as u64);

            let mut dec = FrameDecompressor::new().unwrap();
            let mut restored = Vec::with_capacity(payload.len());
            let mut frame_buf = Vec::new();
            for span in table.frames() {
                let s = span.compressed_offset as usize;
                let e = s + span.compressed_size as usize;
                dec.decompress_exact(
                    &bytes1[s..e],
                    &mut frame_buf,
                    span.decompressed_size as usize,
                )
                .unwrap();
                restored.extend_from_slice(&frame_buf);
            }
            assert_eq!(restored, payload);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_cli_arguments() {
        assert!(parse_args(["zstd-seekable".to_string()]).is_err());
        assert!(
            parse_args(
                [
                    "zstd-seekable",
                    "--input",
                    "a",
                    "--output",
                    "b",
                    "--level",
                    "0"
                ]
                .into_iter()
                .map(String::from)
            )
            .is_err()
        );
        assert!(
            parse_args(
                [
                    "zstd-seekable",
                    "--input",
                    "a",
                    "--output",
                    "b",
                    "--frame-size",
                    "0"
                ]
                .into_iter()
                .map(String::from)
            )
            .is_err()
        );
    }
}
