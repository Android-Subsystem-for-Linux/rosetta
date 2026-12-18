"""Packages a static linux/arm64 binary and pinned CA bundle into a deterministic single-layer OCI layout."""

from __future__ import annotations

import hashlib
import io
import json
import os
import subprocess
import sys
import tarfile
from typing import IO, Any, cast


def parse_status_file(path: str) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path or not os.path.isfile(path):
        return values
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if " " in line:
                k, v = line.split(" ", 1)
                values[k] = v
    return values


def make_info(
    name: str,
    mode: int,
    size: int = 0,
    entry_type: bytes = tarfile.REGTYPE,
) -> tarfile.TarInfo:
    info = tarfile.TarInfo(name=name)
    info.type = entry_type
    info.size = size
    info.mode = mode
    info.mtime = 0
    info.uid = 0
    info.gid = 0
    info.uname = ""
    info.gname = ""
    return info


def add_dir(tf: tarfile.TarFile, name: str, mode: int) -> None:
    tf.addfile(make_info(name, mode, size=0, entry_type=tarfile.DIRTYPE))


def add_bytes(tf: tarfile.TarFile, name: str, data: bytes, mode: int) -> None:
    tf.addfile(make_info(name, mode, size=len(data)), io.BytesIO(data))


def add_file(tf: tarfile.TarFile, name: str, src_path: str, mode: int) -> None:
    size = os.path.getsize(src_path)
    with open(src_path, "rb") as f:
        tf.addfile(make_info(name, mode, size=size), f)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


class HashingWriter:
    def __init__(self, inner: IO[bytes]) -> None:
        self._inner = inner
        self.hasher = hashlib.sha256()

    def write(self, data: bytes) -> int:
        self.hasher.update(data)
        return self._inner.write(data)

    def flush(self) -> None:
        self._inner.flush()

    def close(self) -> None:
        self._inner.close()


def descriptor(media_suffix: str, digest_hex: str, size: int) -> dict[str, Any]:
    return {
        "mediaType": f"application/vnd.oci.image.{media_suffix}",
        "digest": f"sha256:{digest_hex}",
        "size": size,
    }


def main() -> None:
    spec_path, program_src, ca_certs_src, status_path, zstd_bin, out_tar, out_json = sys.argv[1:8]
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)

    status = parse_status_file(status_path)
    created = status.get(spec.get("created_status_key", ""), "1970-01-01T00:00:00Z")

    layer_path = out_tar + ".layer.tar.zst"
    proc = subprocess.Popen(
        [zstd_bin, "-19", "-q", "-f", "--no-progress", "-o", layer_path],
        stdin=subprocess.PIPE,
    )
    try:
        assert proc.stdin is not None
        hashing = HashingWriter(proc.stdin)
        with tarfile.open(
            fileobj=cast(IO[bytes], hashing), mode="w|", format=tarfile.PAX_FORMAT
        ) as tf:
            for dir_name, mode in spec["directories"]:
                add_dir(tf, dir_name, mode)
            add_file(tf, spec["program_path"], program_src, 0o755)
            for path, text in spec["files"]:
                add_bytes(tf, path, text.encode("utf-8"), 0o644)
            add_file(tf, "etc/ssl/certs/ca-certificates.crt", ca_certs_src, 0o644)
        diff_id = hashing.hasher.hexdigest()
        hashing.close()
    except Exception:
        if proc.stdin and not proc.stdin.closed:
            proc.stdin.close()
        proc.kill()
        proc.wait()
        raise
    rc = proc.wait()
    if rc != 0:
        raise RuntimeError(f"zstd compression failed with exit code {rc}")

    layer_sha = sha256_file(layer_path)
    layer_size = os.path.getsize(layer_path)
    image_name = spec["image_name"]

    config_obj = {
        "created": created,
        "architecture": "arm64",
        "os": "linux",
        "config": {
            "Env": spec["environment"],
            "ExposedPorts": {p: {} for p in spec["exposed_ports"]},
            "Volumes": {v: {} for v in spec["volumes"]},
            "WorkingDir": spec["working_directory"],
            "Cmd": ["/" + spec["program_path"]],
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": [f"sha256:{diff_id}"],
        },
        "history": [
            {"created": created, "created_by": "bazel oci_image"},
        ],
    }
    config_bytes = json.dumps(config_obj, separators=(",", ":")).encode("utf-8")
    config_sha = sha256_bytes(config_bytes)

    manifest_obj = {
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": descriptor("config.v1+json", config_sha, len(config_bytes)),
        "layers": [descriptor("layer.v1.tar+zstd", layer_sha, layer_size)],
    }
    manifest_bytes = json.dumps(manifest_obj, separators=(",", ":")).encode("utf-8")
    manifest_sha = sha256_bytes(manifest_bytes)
    image_ref = f"{image_name}:{manifest_sha[:12]}"

    manifest_desc = descriptor("manifest.v1+json", manifest_sha, len(manifest_bytes))
    manifest_desc["platform"] = {"architecture": "arm64", "os": "linux"}
    manifest_desc["annotations"] = {
        "io.containerd.image.name": f"docker.io/{image_ref}",
        "org.opencontainers.image.ref.name": image_ref,
    }
    index_obj = {
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [manifest_desc],
    }
    index_bytes = json.dumps(index_obj, separators=(",", ":")).encode("utf-8")

    with tarfile.open(out_tar, mode="w", format=tarfile.PAX_FORMAT) as tf:
        add_bytes(tf, "oci-layout", b'{"imageLayoutVersion":"1.0.0"}', 0o644)
        add_bytes(tf, "index.json", index_bytes, 0o644)
        add_bytes(tf, f"blobs/sha256/{config_sha}", config_bytes, 0o644)
        add_bytes(tf, f"blobs/sha256/{manifest_sha}", manifest_bytes, 0o644)
        add_file(tf, f"blobs/sha256/{layer_sha}", layer_path, 0o644)

    os.unlink(layer_path)

    metadata = {"imageRef": image_ref, "digest": f"sha256:{manifest_sha}"}
    with open(out_json, "w", encoding="utf-8") as f:
        f.write(json.dumps(metadata, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
