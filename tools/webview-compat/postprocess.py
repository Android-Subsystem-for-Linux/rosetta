"""Post-process a static SvelteKit dist directory for Android 10+ (Chromium 74+) WebViews."""

import os
import shutil
import subprocess
import sys
import tarfile
import tempfile


def main() -> None:
    (
        pkg_rel,
        pnpm_bin,
        node_bin,
        store_tar,
        workspace_tar,
        manifest_file,
        raw_dist,
        out_dir,
        theme_style_id,
    ) = sys.argv[1:10]
    pnpm_abs = os.path.abspath(pnpm_bin)
    node_abs = os.path.abspath(node_bin)
    node_dir = os.path.dirname(node_abs)
    store_tar_abs = os.path.abspath(store_tar)
    workspace_tar_abs = os.path.abspath(workspace_tar)
    raw_dist_abs = os.path.abspath(raw_dist)
    out_abs = os.path.abspath(out_dir)

    with open(manifest_file, encoding="utf-8") as f:
        entries = [line.strip().split("\t", 1) for line in f if line.strip()]

    with tempfile.TemporaryDirectory(prefix="webview-compat-") as tmp:
        work = os.path.join(tmp, "work")
        store = os.path.join(tmp, "store")
        home = os.path.join(tmp, "home")
        staged_dist = os.path.join(tmp, "dist")
        os.makedirs(work, exist_ok=True)
        os.makedirs(store, exist_ok=True)
        os.makedirs(home, exist_ok=True)

        with tarfile.open(store_tar_abs, "r") as tf:
            tf.extractall(store, filter="data")
        with tarfile.open(workspace_tar_abs, "r") as tf:
            tf.extractall(work, filter="data")

        for src_path, rel in entries:
            dst = os.path.join(work, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(src_path, dst)

        env = dict(os.environ)
        env.pop("NODE_ENV", None)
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
                "--filter",
                f"{{{pkg_rel}}}...",
                "--store-dir",
                store,
            ],
            cwd=work,
            env=env,
            check=True,
        )

        shutil.copytree(raw_dist_abs, staged_dist)
        for root, dirs, files in os.walk(staged_dist):
            os.chmod(root, 0o755)
            for name in dirs:
                os.chmod(os.path.join(root, name), 0o755)
            for name in files:
                os.chmod(os.path.join(root, name), 0o644)
        pkg_dir = os.path.join(work, *pkg_rel.split("/"))
        cmd = [node_abs, os.path.join(pkg_dir, "cli.mjs"), staged_dist]
        if theme_style_id:
            cmd.append("--theme-style-id=" + theme_style_id)
        subprocess.run(cmd, cwd=pkg_dir, env=env, check=True)

        if os.path.exists(out_abs):
            shutil.rmtree(out_abs)
        shutil.copytree(staged_dist, out_abs)


if __name__ == "__main__":
    main()
