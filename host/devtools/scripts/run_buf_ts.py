"""Runs Bazel's rules_buf with hermetic protoc-gen-ts js_binary to generate devtools TS protos."""

import json
import os
import subprocess
import sys
import tempfile


def main():
    buf_bin, plugin_bin, proto_dir, binpb, out_dir = sys.argv[1:6]
    buf_abs = os.path.abspath(buf_bin)
    plugin_abs = os.path.abspath(plugin_bin)
    proto_dir_abs = os.path.abspath(proto_dir)
    binpb_abs = os.path.abspath(binpb)
    out_abs = os.path.abspath(out_dir)

    os.makedirs(out_abs, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="buf-ts-") as tmp:
        template = os.path.join(tmp, "buf.gen.yaml")
        cfg = {
            "version": "v2",
            "clean": True,
            "inputs": [
                {"directory": proto_dir_abs},
                {"binary_image": binpb_abs},
            ],
            "plugins": [
                {
                    "local": [plugin_abs],
                    "out": out_abs,
                    "opt": ["ts_nocheck", "force_disable_services"],
                    "include_imports": True,
                    "include_wkt": True,
                }
            ],
        }
        with open(template, "w", encoding="utf-8") as f:
            json.dump(cfg, f)

        env = dict(os.environ)
        env["HOME"] = tmp
        env["XDG_CACHE_HOME"] = os.path.join(tmp, "cache")
        env["XDG_CONFIG_HOME"] = os.path.join(tmp, "config")

        subprocess.run(
            [buf_abs, "generate", "--template", template],
            env=env,
            check=True,
        )


if __name__ == "__main__":
    main()
