//! Computes `SHIM_COMPILER_FINGERPRINT` from an explicit manifest, filtered `Cargo.lock`
//! dependency closure, and Starlark-supplied Rust toolchain identity metadata.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    env, fs,
    path::PathBuf,
};

fn hash_field(hasher: &mut xxhash_rust::xxh3::Xxh3, value: &[u8]) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[derive(Default)]
struct LockPackage<'a> {
    name: &'a str,
    version: &'a str,
    source: &'a str,
    checksum: &'a str,
    dependencies: Vec<&'a str>,
}

fn parse_quoted(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().strip_suffix(',')?;
    trimmed.trim().strip_prefix('"')?.strip_suffix('"')
}

fn parse_quoted_value(raw: &str) -> Option<&str> {
    raw.trim().strip_prefix('"')?.strip_suffix('"')
}

fn parse_cargo_lock(text: &str) -> Vec<LockPackage<'_>> {
    let mut packages = Vec::new();
    let mut current: Option<LockPackage<'_>> = None;
    let mut in_deps = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            if let Some(pkg) = current.take() {
                packages.push(pkg);
            }
            current = Some(LockPackage::default());
            in_deps = false;
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(pkg) = current.take() {
                packages.push(pkg);
            }
            in_deps = false;
            continue;
        }
        let Some(pkg) = current.as_mut() else {
            continue;
        };
        if in_deps {
            if let Some(rest) = trimmed.strip_suffix(']') {
                if let Some(dep) = parse_quoted_value(rest) {
                    pkg.dependencies.push(dep);
                }
                in_deps = false;
                continue;
            }
            if let Some(dep) = parse_quoted(trimmed).or_else(|| parse_quoted_value(trimmed)) {
                pkg.dependencies.push(dep);
            }
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "name" => {
                if let Some(v) = parse_quoted_value(val) {
                    pkg.name = v;
                }
            }
            "version" => {
                if let Some(v) = parse_quoted_value(val) {
                    pkg.version = v;
                }
            }
            "source" => {
                if let Some(v) = parse_quoted_value(val) {
                    pkg.source = v;
                }
            }
            "checksum" => {
                if let Some(v) = parse_quoted_value(val) {
                    pkg.checksum = v;
                }
            }
            "dependencies" => {
                if let Some(inner) = val.strip_prefix('[') {
                    if let Some(closed) = inner.strip_suffix(']') {
                        for item in closed.split(',') {
                            if let Some(dep) = parse_quoted_value(item) {
                                pkg.dependencies.push(dep);
                            }
                        }
                    } else {
                        if let Some(dep) = parse_quoted(inner) {
                            pkg.dependencies.push(dep);
                        }
                        in_deps = true;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(pkg) = current.take() {
        packages.push(pkg);
    }
    packages
}

fn hash_cargo_lock_closure(
    hasher: &mut xxhash_rust::xxh3::Xxh3,
    lock_text: &str,
    root_package: &str,
) {
    let packages = parse_cargo_lock(lock_text);
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, pkg) in packages.iter().enumerate() {
        by_name.entry(pkg.name).or_default().push(idx);
    }

    let roots = by_name
        .get(root_package)
        .unwrap_or_else(|| panic!("package {root_package:?} not found in Cargo.lock"));
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for &idx in roots {
        if visited.insert(idx) {
            queue.push_back(idx);
        }
    }

    while let Some(idx) = queue.pop_front() {
        for dep in &packages[idx].dependencies {
            let mut parts = dep.split_whitespace();
            let Some(dep_name) = parts.next() else {
                continue;
            };
            let dep_ver = parts.next().filter(|tok| !tok.starts_with('('));
            let Some(candidates) = by_name.get(dep_name) else {
                continue;
            };
            for &cand in candidates {
                if dep_ver.is_none_or(|ver| packages[cand].version == ver) && visited.insert(cand) {
                    queue.push_back(cand);
                }
            }
        }
    }

    let mut closure: Vec<&LockPackage<'_>> =
        visited.into_iter().map(|idx| &packages[idx]).collect();
    closure.sort_by(|a, b| {
        (a.name, a.version, a.source, a.checksum).cmp(&(b.name, b.version, b.source, b.checksum))
    });

    hash_field(hasher, b"CARGO_LOCK_CLOSURE");
    hash_field(hasher, root_package.as_bytes());
    for pkg in closure {
        hash_field(hasher, pkg.name.as_bytes());
        hash_field(hasher, pkg.version.as_bytes());
        hash_field(hasher, pkg.source.as_bytes());
        hash_field(hasher, pkg.checksum.as_bytes());
        let mut deps = pkg.dependencies.clone();
        deps.sort_unstable();
        for dep in deps {
            hash_field(hasher, dep.as_bytes());
        }
    }
}

fn compute_digest(
    manifest: &str,
    read_file: impl Fn(&str) -> Vec<u8>,
    lock_text: &str,
    root: &str,
) -> u128 {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut entries = Vec::new();
    for raw in manifest.lines() {
        let Some((kind, payload)) = raw.split_once('\t') else {
            panic!("invalid manifest line: {raw}");
        };
        entries.push((kind, payload));
    }
    entries.sort_unstable();

    for (kind, payload) in entries {
        match kind {
            "F" => {
                let Some((logical, path)) = payload.split_once('\t') else {
                    panic!("invalid file entry: {payload}");
                };
                hash_field(&mut hasher, logical.as_bytes());
                let bytes = read_file(path);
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

    hash_cargo_lock_closure(&mut hasher, lock_text, root);
    hasher.digest128()
}

fn main() {
    let mut args = env::args_os().skip(1);
    let manifest_path = PathBuf::from(
        args.next()
            .expect("usage: fingerprint_gen <manifest> <cargo_lock> <root_package> <out_env>"),
    );
    let cargo_lock_path = PathBuf::from(args.next().expect("cargo_lock"));
    let root_package = args
        .next()
        .expect("root_package")
        .into_string()
        .expect("root_package must be valid UTF-8");
    let out_env = PathBuf::from(args.next().expect("out_env"));

    let manifest = fs::read_to_string(&manifest_path).expect("read fingerprint manifest");
    let lock_text = fs::read_to_string(&cargo_lock_path).expect("read Cargo.lock");
    let digest = compute_digest(
        &manifest,
        |path| fs::read(path).unwrap_or_else(|err| panic!("read fingerprint input {path}: {err}")),
        &lock_text,
        &root_package,
    );

    let content = format!("SHIM_COMPILER_FINGERPRINT={digest:032x}\n");
    fs::write(&out_env, content).expect("write fingerprint env file");
}

#[cfg(test)]
mod tests {
    use super::compute_digest;

    #[test]
    fn cargo_lock_closure_ignores_unrelated_crates_and_tracks_transitive_changes() {
        let base_lock = r#"
[[package]]
name = "shim"
version = "0.1.0"
dependencies = [
 "dep_a",
 "dup 1.0.0",
]

[[package]]
name = "dep_a"
version = "0.5.0"
checksum = "aaa"
dependencies = [
 "dep_b",
]

[[package]]
name = "dep_b"
version = "0.2.0"
checksum = "bbb"

[[package]]
name = "dup"
version = "1.0.0"
checksum = "111"

[[package]]
name = "dup"
version = "2.0.0"
checksum = "222"

[[package]]
name = "unrelated_webui"
version = "9.9.9"
checksum = "zzz"
"#;

        let unrelated_bumped = base_lock
            .replace("version = \"9.9.9\"", "version = \"10.0.0\"")
            .replace("checksum = \"222\"", "checksum = \"333\"");
        let transitive_bumped = base_lock.replace("checksum = \"bbb\"", "checksum = \"ccc\"");
        let manifest_a = "M\tRUSTC_VERSION=1.100.1\nM\tTARGET=aarch64-linux-android\n";
        let manifest_b = "M\tTARGET=aarch64-linux-android\nM\tRUSTC_VERSION=1.100.1\n";

        let d_base = compute_digest(manifest_a, |_| Vec::new(), base_lock, "shim");
        let d_reordered = compute_digest(manifest_b, |_| Vec::new(), &unrelated_bumped, "shim");
        let d_transitive = compute_digest(manifest_a, |_| Vec::new(), &transitive_bumped, "shim");

        assert_eq!(d_base, d_reordered);
        assert_ne!(d_base, d_transitive);
    }
}
