"""Build a deterministic zstd-compressed OCI layer and export a rules_oci layout directory."""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tarfile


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


def build_layer(
    spec_path: str,
    program_src: str,
    ca_certs_src: str,
    zstd_bin: str,
    out_layer: str,
) -> None:
    with open(spec_path, encoding="utf-8") as f:
        spec = json.load(f)

    # rules_oci's descriptor.sh detects zstd layers and computes diffid by decompressing;
    # compress with the workspace @zstd//:zstd_cli -T8 to keep compression fast and parallel.
    proc = subprocess.Popen(
        [zstd_bin, "-19", "-T8", "-q", "-f", "--no-progress", "-o", out_layer],
        stdin=subprocess.PIPE,
    )
    try:
        assert proc.stdin is not None
        with tarfile.open(
            name=None, fileobj=proc.stdin, mode="w|", format=tarfile.PAX_FORMAT
        ) as tf:
            for dir_name, mode in spec["directories"]:
                add_dir(tf, dir_name, mode)
            add_file(tf, spec["program_path"], program_src, 0o755)
            for path, text in spec["files"]:
                add_bytes(tf, path, text.encode("utf-8"), 0o644)
            add_file(tf, "etc/ssl/certs/ca-certificates.crt", ca_certs_src, 0o644)
        proc.stdin.close()
    except Exception:
        if proc.stdin and not proc.stdin.closed:
            proc.stdin.close()
        proc.kill()
        proc.wait()
        raise
    rc = proc.wait()
    if rc != 0:
        raise RuntimeError(f"zstd compression failed with exit code {rc}")


def export_layout(layout_dir: str, image_name: str, out_tar: str, out_json: str) -> None:
    with open(os.path.join(layout_dir, "index.json"), encoding="utf-8") as f:
        index_obj = json.load(f)

    manifests = index_obj.get("manifests", [])
    if len(manifests) != 1:
        raise RuntimeError(f"Expected 1 manifest in {layout_dir}/index.json, got {len(manifests)}")

    manifest_desc = manifests[0]
    digest = str(manifest_desc["digest"])
    if not digest.startswith("sha256:"):
        raise RuntimeError(f"Expected sha256 manifest digest, got {digest!r}")
    manifest_sha = digest.removeprefix("sha256:")
    image_ref = f"{image_name}:{manifest_sha[:12]}"

    manifest_desc["platform"] = {"architecture": "arm64", "os": "linux"}
    annotations = dict(manifest_desc.get("annotations", {}))
    annotations["io.containerd.image.name"] = f"docker.io/{image_ref}"
    annotations["org.opencontainers.image.ref.name"] = image_ref
    manifest_desc["annotations"] = annotations
    index_bytes = json.dumps(index_obj, separators=(",", ":")).encode("utf-8")

    blobs_dir = os.path.join(layout_dir, "blobs")
    blob_entries: list[str] = []
    for root, _, files in os.walk(blobs_dir):
        for name in files:
            full = os.path.join(root, name)
            rel = os.path.relpath(full, layout_dir).replace(os.sep, "/")
            blob_entries.append(rel)
    blob_entries.sort()

    with tarfile.open(out_tar, mode="w", format=tarfile.PAX_FORMAT) as tf:
        add_file(tf, "oci-layout", os.path.join(layout_dir, "oci-layout"), 0o644)
        add_bytes(tf, "index.json", index_bytes, 0o644)
        for rel in blob_entries:
            add_file(tf, rel, os.path.join(layout_dir, rel), 0o644)

    metadata = {"imageRef": image_ref, "digest": digest}
    with open(out_json, "w", encoding="utf-8") as f:
        f.write(json.dumps(metadata, separators=(",", ":")) + "\n")


def main() -> None:
    mode = sys.argv[1]
    if mode == "layer":
        build_layer(*sys.argv[2:7])
    elif mode == "export":
        export_layout(*sys.argv[2:6])
    else:
        raise ValueError(f"unknown oci_image mode: {mode!r}")


if __name__ == "__main__":
    main()
