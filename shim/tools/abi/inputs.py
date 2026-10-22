"""Record the Go compiler's selected source closure and repository inventories."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

SUFFIXES = (".go", ".c", ".cc", ".cpp", ".cxx", ".m", ".f", ".F", ".for", ".f90", ".s", ".S", ".sx", ".h", ".hh", ".hpp", ".hxx", ".syso")
FILE_GROUPS = ("GoFiles", "CgoFiles", "CFiles", "CXXFiles", "MFiles", "FFiles", "SFiles", "HFiles", "SysoFiles", "EmbedFiles")


def fnv(data):
    value = 14695981039346656037
    for byte in data:
        value = ((value ^ byte) * 1099511628211) & 0xFFFFFFFFFFFFFFFF
    return f"{value:016x}"


def digest(path):
    data = path.read_bytes()
    return {"sha256": hashlib.sha256(data).hexdigest(), "fnv1a64": fnv(data)}


def objects(text):
    decoder = json.JSONDecoder()
    while text.strip():
        item, end = decoder.raw_decode(text.lstrip())
        yield item
        text = text.lstrip()[end:]


def capture(repo, packages, tools, identity, target):
    files, directories, external = {}, {}, []
    for package in packages:
        directory = Path(package["Dir"])
        selected = set()
        for group in FILE_GROUPS:
            selected.update(package.get(group, []))
        if directory.is_relative_to(repo):
            relative = directory.relative_to(repo).as_posix()
            directories[relative] = sorted(
                p.name for p in directory.iterdir()
                if p.is_file() and p.suffix in SUFFIXES
            )
            for name in sorted(selected):
                path = directory / name
                files[path.relative_to(repo).as_posix()] = digest(path)
        else:
            records = {name: digest(directory / name)["sha256"] for name in sorted(selected)}
            external.append({"package": package["ImportPath"], "module": package.get("Module"), "files": records})
    for name in ("gradle.properties", "core/build.gradle.kts", "core/go.mod", "core/go.sum", "third_party/gvisor/go.mod", "third_party/gvisor/go.sum"):
        if (repo / name).is_file():
            files[name] = digest(repo / name)
    for path in tools.rglob("*"):
        if path.is_file() and path.suffix in (".py", ".go"):
            files[path.relative_to(repo).as_posix()] = digest(path)
    result = {
        "schema_version": 1,
        "target": target,
        "compiler": identity,
        "directory_suffixes": list(SUFFIXES),
        "repo_files": dict(sorted(files.items())),
        "repo_directories": dict(sorted(directories.items())),
        "external_packages": sorted(external, key=lambda p: p["package"]),
    }
    # Module cache filesystem paths are machine-local, never ABI identity.
    for package in result["external_packages"]:
        module = package["module"]
        if module:
            package["module"] = {k: module[k] for k in ("Path", "Version", "Sum", "GoVersion") if k in module}
    return result


def check(repo, manifest):
    for name, expected in manifest["repo_files"].items():
        if digest(repo / name) != expected:
            raise ValueError(f"stale ABI source: {name}")
    suffixes = tuple(manifest["directory_suffixes"])
    for name, expected in manifest["repo_directories"].items():
        actual = sorted(p.name for p in (repo / name).iterdir() if p.is_file() and p.suffix in suffixes)
        if actual != expected:
            raise ValueError(f"stale ABI directory: {name}")


def check_generated(repo, output, report):
    """Use the same Rust validator as Cargo, without a second source manifest."""
    work = Path(tempfile.mkdtemp(prefix="check-", dir=report.resolve()))
    source = work / "check.rs"
    def literal(path):
        value, marks = str(path.resolve()), "#"
        while '"' + marks in value:
            marks += "#"
        return f'r{marks}"{value}"{marks}'
    validator = literal(repo / "shim/build_support/abi.rs")
    metadata = literal(output / "hosted_arm64_sources.rs")
    source.write_text(f"#[path = {validator}] mod abi;\n"
                      f"mod sources {{ include!({metadata}); }}\n"
                      "fn main() { let root = std::env::args_os().nth(1).expect(\"shim path\"); "
                      "abi::verify(std::path::Path::new(&root), "
                      "sources::REPO_FILES, sources::REPO_DIRECTORIES, sources::DIRECTORY_SUFFIXES); }\n")
    commands = [[os.environ.get("RUSTC", "rustc"), "--edition=2024", str(source), "-o", str(work / "check")],
                [str(work / "check"), str((repo / "shim").resolve())]]
    write(work / "commands.json", commands)
    for index, command in enumerate(commands):
        result = subprocess.run(command, capture_output=True, text=True)
        (work / f"{index}.stdout").write_text(result.stdout)
        (work / f"{index}.stderr").write_text(result.stderr)
        if result.returncode:
            raise RuntimeError(f"ABI source check failed: {result.stderr}; evidence: {work}")


def write(path, value):
    path.write_text(json.dumps(value, sort_keys=True, indent=2) + "\n")
