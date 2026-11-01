#!/usr/bin/env python3
"""按原始 Box64 CTest 清单串行运行 Hosted 测试并逐字节核对参考输出。"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import time


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--rootfs", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--mask", default="80")
    parser.add_argument("--timeout", type=int, default=120)
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[3]
    manifest_path = args.manifest.resolve()
    manifest = json.loads(manifest_path.read_text())
    rootfs = args.rootfs.resolve()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    results = []
    for test in manifest["tests"]:
        name = test["name"]
        definitions = dict(
            item.split("=", 1) for item in test["command"]
            if item.startswith("TEST_") and "=" in item
        )
        source = Path(definitions["TEST_ARGS"])
        guest = "/box64/" + source.relative_to(repo / "third_party/box64").as_posix()
        arguments = [guest]
        if definitions.get("TEST_ARGS2"):
            arguments.append(definitions["TEST_ARGS2"])
        report = output / name
        report.mkdir(parents=True, exist_ok=True)
        environment = [item for property in test.get("properties", [])
                       if property["name"] == "ENVIRONMENT"
                       for item in property["value"]]
        command = [
            "bash", "shim/tools/hosted-tests.sh", args.device, str(report), str(rootfs),
            args.mask, "--env", "BOX64_NOBANNER=1", "--env", "BOX64_LOG=0",
            "--env", "BOX64_LD_LIBRARY_PATH=/box64/x64lib",
            *[argument for item in environment
              # 清单里的库路径是宿主目录；guest 内固定使用 /box64/x64lib。
              if not item.startswith("BOX64_LD_LIBRARY_PATH=") for argument in ("--env", item)],
            "--", "/rosetta", *arguments,
        ]
        started = time.monotonic()
        try:
            result = subprocess.run(command, cwd=repo, text=True,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    timeout=args.timeout)
            returncode = result.returncode
            log = result.stdout
        except subprocess.TimeoutExpired as error:
            returncode = 124
            log = error.stdout or ""
        (report / "runner.log").write_text(log)
        reference = Path(definitions["TEST_REFERENCE"])
        stdout = report / "guest.stdout"
        matches = stdout.exists() and stdout.read_bytes() == reference.read_bytes()
        results.append({
            "name": name,
            "rc": returncode,
            "reference_match": matches,
            "seconds": round(time.monotonic() - started, 3),
            "environment": environment,
            "command": command,
        })
        print(f"{name}: rc={returncode} reference={'MATCH' if matches else 'DIFF'}", flush=True)
    passed = sum(item["rc"] == 0 and item["reference_match"] for item in results)
    summary = {
        "device": args.device,
        "mask": args.mask,
        "manifest": str(manifest_path),
        "manifest_sha256": digest(manifest_path),
        "rootfs": str(rootfs),
        "rootfs_files": {
            path.relative_to(rootfs).as_posix(): digest(path)
            for path in sorted(rootfs.rglob("*")) if path.is_file()
        },
        "passed": passed,
        "total": len(results),
        "tests": results,
    }
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(f"Box64 Hosted: {passed}/{len(results)} passed; summary: {output / 'summary.json'}")
    return int(passed != len(results))


if __name__ == "__main__":
    raise SystemExit(main())
