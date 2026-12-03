"""Builds the Arcane SvelteKit frontend completely offline using Bazel's Node 26.14.0 and pnpm 12.22.0 store."""

import os
import shutil
import subprocess
import sys
import tarfile
import tempfile


def copy_repo_files(src_root, dst_root, rel_paths):
    for rel in rel_paths:
        src = os.path.join(src_root, rel)
        dst = os.path.join(dst_root, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copy2(src, dst)


def main():
    pnpm_bin, node_bin, store_tar, manifest_file, out_dir = sys.argv[1:6]
    pnpm_abs = os.path.abspath(pnpm_bin)
    node_dir = os.path.dirname(os.path.abspath(node_bin))
    store_tar_abs = os.path.abspath(store_tar)
    out_abs = os.path.abspath(out_dir)

    with open(manifest_file, "r", encoding="utf-8") as f:
        entries = [line.strip().split("\t", 1) for line in f if line.strip()]

    with tempfile.TemporaryDirectory(prefix="arcane-fe-") as tmp:
        work = os.path.join(tmp, "work")
        store = os.path.join(tmp, "store")
        home = os.path.join(tmp, "home")
        os.makedirs(work, exist_ok=True)
        os.makedirs(store, exist_ok=True)
        os.makedirs(home, exist_ok=True)

        with tarfile.open(store_tar_abs, "r") as tf:
            tf.extractall(store)

        for src_path, rel in entries:
            dst = os.path.join(work, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(src_path, dst)

        env = dict(os.environ)
        base_path = env.get("PATH") or os.defpath
        env["PATH"] = node_dir + os.pathsep + base_path
        env["HOME"] = home
        env["CI"] = "true"
        env["NODE_OPTIONS"] = "--max-old-space-size=4096"
        env["PNPM_MANAGE_PACKAGE_MANAGER_VERSIONS"] = "false"

        subprocess.run(
            [
                pnpm_abs,
                "install",
                "--offline",
                "--frozen-lockfile",
                "--trust-lockfile",
                "--store-dir",
                store,
                "--filter",
                "./frontend...",
            ],
            cwd=work,
            env=env,
            check=True,
        )
        subprocess.run(
            [
                pnpm_abs,
                "--filter",
                "./frontend",
                "run",
                "build",
            ],
            cwd=work,
            env=env,
            check=True,
        )

        dist_dir = os.path.join(work, "backend", "frontend", "dist")
        if not os.path.isdir(dist_dir):
            raise RuntimeError(f"arcane frontend build did not produce {dist_dir}")
        if os.path.exists(out_abs):
            shutil.rmtree(out_abs)
        shutil.copytree(dist_dir, out_abs)


if __name__ == "__main__":
    main()
