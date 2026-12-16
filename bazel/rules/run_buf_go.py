"""Run pinned rules_buf `buf generate` with Go protobuf & gRPC plugins."""

import os
import subprocess
import sys
import tempfile


def main():
    buf_bin = os.path.abspath(sys.argv[1])
    protoc_gen_go = os.path.abspath(sys.argv[2])
    protoc_gen_go_grpc = os.path.abspath(sys.argv[3])
    proto_dir = os.path.abspath(sys.argv[4])
    out_root = os.path.abspath(sys.argv[5])
    proto_paths = sys.argv[6:]

    os.makedirs(out_root, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmpdir:
        template = os.path.join(tmpdir, "buf.gen.yaml")
        with open(template, "w", encoding="utf-8") as f:
            f.write(
                f"version: v2\n"
                f"plugins:\n"
                f"  - local: {protoc_gen_go}\n"
                f"    out: {out_root}\n"
                f"    opt: paths=source_relative\n"
                f"  - local: {protoc_gen_go_grpc}\n"
                f"    out: {out_root}\n"
                f"    opt: paths=source_relative\n"
            )
        env = os.environ.copy()
        env["HOME"] = tmpdir
        env["XDG_CACHE_HOME"] = os.path.join(tmpdir, "cache")
        cmd = [buf_bin, "generate", "--template", template, "."]
        for rel in proto_paths:
            cmd.extend(["--path", rel])
        subprocess.run(
            cmd,
            cwd=proto_dir,
            check=True,
            env=env,
        )


if __name__ == "__main__":
    main()
