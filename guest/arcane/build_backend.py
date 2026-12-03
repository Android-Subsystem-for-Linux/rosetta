"""Builds the Arcane linux/arm64 static Go backend completely offline with embedded frontend dist."""

import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile


def parse_status_file(path):
    values = {}
    if not path or not os.path.isfile(path):
        return values
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if " " in line:
                k, v = line.split(" ", 1)
                values[k] = v
    return values


def main():
    go_bin, modcache_tar, manifest_file, dist_dir, frontend_pkg_json, status_file, out_bin = sys.argv[1:8]
    go_abs = os.path.abspath(go_bin)
    go_root = os.path.dirname(os.path.dirname(go_abs))
    modcache_tar_abs = os.path.abspath(modcache_tar)
    dist_abs = os.path.abspath(dist_dir)
    out_abs = os.path.abspath(out_bin)

    with open(frontend_pkg_json, "r", encoding="utf-8") as f:
        version = json.load(f)["version"]

    status = parse_status_file(status_file)
    revision = status.get("STABLE_ARCANE_REVISION", "unknown")

    with open(manifest_file, "r", encoding="utf-8") as f:
        entries = [line.strip().split("\t", 1) for line in f if line.strip()]

    with tempfile.TemporaryDirectory(prefix="arcane-be-") as tmp:
        work = os.path.join(tmp, "work")
        modcache = os.path.join(tmp, "modcache")
        gocache = os.path.join(tmp, "gocache")
        gopath = os.path.join(tmp, "gopath")
        os.makedirs(work, exist_ok=True)
        os.makedirs(modcache, exist_ok=True)
        os.makedirs(gocache, exist_ok=True)
        os.makedirs(gopath, exist_ok=True)

        with tarfile.open(modcache_tar_abs, "r") as tf:
            tf.extractall(modcache)

        for src_path, rel in entries:
            dst = os.path.join(work, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(src_path, dst)

        dist_dst = os.path.join(work, "backend", "frontend", "dist")
        os.makedirs(os.path.dirname(dist_dst), exist_ok=True)
        shutil.copytree(dist_abs, dist_dst)

        env = dict(os.environ)
        env.update(
            {
                "GOROOT": go_root,
                "GOPATH": gopath,
                "GOMODCACHE": modcache,
                "GOCACHE": gocache,
                "GOWORK": "off",
                "GOPROXY": "off",
                "GOSUMDB": "off",
                "GOTOOLCHAIN": "local",
                "CGO_ENABLED": "0",
                "GOOS": "linux",
                "GOARCH": "arm64",
                "GOFLAGS": "-buildvcs=false -mod=readonly",
            }
        )

        ldflags = (
            f"-w -s "
            f"-X getarcane.dev/arcane/v3/internal/config.Version={version} "
            f"-X getarcane.dev/arcane/v3/internal/config.Revision={revision}"
        )
        subprocess.run(
            [
                go_abs,
                "build",
                "-ldflags",
                ldflags,
                "-trimpath",
                "-o",
                out_abs,
                "./cmd/main.go",
            ],
            cwd=os.path.join(work, "backend"),
            env=env,
            check=True,
        )


if __name__ == "__main__":
    main()
