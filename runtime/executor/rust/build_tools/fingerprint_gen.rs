//! Computes `SHIM_COMPILER_FINGERPRINT` from an explicit manifest and compiler identity.

use std::{env, fs, path::PathBuf, process::Command};

fn hash_field(hasher: &mut xxhash_rust::xxh3::Xxh3, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn main() {
    let mut args = env::args_os().skip(1);
    let manifest_path = PathBuf::from(
        args.next()
            .expect("usage: fingerprint_gen <manifest> <rustc> <out_env>"),
    );
    let rustc_bin = PathBuf::from(args.next().expect("rustc"));
    let out_env = PathBuf::from(args.next().expect("out_env"));

    let manifest = fs::read_to_string(&manifest_path).expect("read fingerprint manifest");
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut entries = Vec::new();
    for raw in manifest.lines() {
        let Some((kind, payload)) = raw.split_once('\t') else {
            panic!("invalid manifest line: {raw}");
        };
        entries.push((kind, payload));
    }
    entries.sort();

    for (kind, payload) in entries {
        match kind {
            "F" => {
                let Some((logical, path)) = payload.split_once('\t') else {
                    panic!("invalid file entry: {payload}");
                };
                hash_field(&mut hasher, logical.as_bytes());
                let bytes = fs::read(path)
                    .unwrap_or_else(|err| panic!("read fingerprint input {path}: {err}"));
                hash_field(&mut hasher, &bytes);
            }
            "M" => {
                let Some((key, val)) = payload.split_once('=') else {
                    panic!("invalid metadata entry: {payload}");
                };
                hash_field(&mut hasher, key.as_bytes());
                hash_field(&mut hasher, val.as_bytes());
            }
            other => panic!("unknown manifest kind: {other}"),
        }
    }

    let rustc = Command::new(rustc_bin)
        .args(["--version", "--verbose"])
        .output()
        .expect("query Rust compiler identity");
    assert!(
        rustc.status.success(),
        "Rust compiler identity query failed"
    );
    hash_field(&mut hasher, &rustc.stdout);

    let content = format!("SHIM_COMPILER_FINGERPRINT={:032x}\n", hasher.digest128());
    fs::write(&out_env, content).expect("write fingerprint env file");
}
