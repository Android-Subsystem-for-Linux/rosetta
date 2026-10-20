#!/usr/bin/env python3
"""Run only the diagnostic APK; retain exact APK hashes, logcat and results."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import time
import uuid
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--apk", type=Path, default=Path(__file__).parent / "build/outputs/apk/debug/dbt_fgs_probe-debug.apk")
    sdk = Path(os.environ.get("ANDROID_HOME", Path.home() / "Library/Android/sdk"))
    parser.add_argument("--adb", default=shutil.which("adb") or str(sdk / "platform-tools/adb"))
    parser.add_argument("--install", action="store_true")
    parser.add_argument("--roles", nargs="+", choices=["A", "B"], default=["A"])
    parser.add_argument("--orders", nargs="+", choices=["rust_only", "go_before", "go_after"], default=["rust_only"])
    parser.add_argument("--cross-process", action="store_true")
    parser.add_argument("--timeout", type=float, default=60)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    adb = [args.adb, "-s", args.serial]

    def call(*command):
        return subprocess.check_output([*adb, *command], text=True, stderr=subprocess.STDOUT).strip()

    try:
        page_size = int(call("shell", "getconf PAGESIZE"))
    except subprocess.CalledProcessError:
        smaps = call("shell", "cat /proc/self/smaps")
        page_size = next(int(line.split()[1]) * 1024 for line in smaps.splitlines()
                         if line.startswith("KernelPageSize:"))
    environment = {
        "serial": args.serial,
        "abi": call("shell", "getprop ro.product.cpu.abi"),
        "page_size": page_size,
        "sdk": call("shell", "getprop ro.build.version.sdk"),
    }
    if environment["abi"] != "arm64-v8a" or environment["page_size"] != 4096:
        raise RuntimeError(f"This probe requires arm64 and 4 KiB pages: {environment}")
    apk = args.apk.resolve()
    environment["apk_sha256"] = hashlib.sha256(apk.read_bytes()).hexdigest()
    with zipfile.ZipFile(apk) as archive:
        environment["libraries"] = {
            name: hashlib.sha256(archive.read(name)).hexdigest()
            for name in archive.namelist() if name.startswith("lib/") and name.endswith(".so")
        }
    shutil.copyfile(apk, args.output / "probe.apk")
    if args.install:
        (args.output / "install.txt").write_text(call("install", "-r", str(apk)) + "\n")
    packages = call("shell", "pm path com.github.rosetta.dbtprobe").splitlines()
    if len(packages) != 1 or not packages[0].startswith("package:"):
        raise RuntimeError(f"Expected one installed diagnostic APK: {packages}")
    installed = packages[0].removeprefix("package:")
    environment["installed_apk_sha256"] = call("shell", "sha256sum " + shlex.quote(installed)).split()[0]
    if environment["installed_apk_sha256"] != environment["apk_sha256"]:
        raise RuntimeError("Installed APK differs from the recorded APK; rebuild/install the intended version")
    (args.output / "environment.json").write_text(json.dumps(environment, indent=2) + "\n")
    results = []
    # Foreground UI makes the start valid even with per-app background limits.
    try:
        (args.output / "activity-start.txt").write_text(call(
            "shell", "am start -W -n com.github.rosetta.dbtprobe/.ProbeActivity") + "\n")
        # Sequential: the other Service serves only as the writer in each round.
        for role in args.roles:
            for order in args.orders:
                run_id = str(uuid.uuid4())
                name = f"{role}-{order}"
                log_path = args.output / f"{name}-logcat.txt"
                with log_path.open("wb") as output:
                    capture = subprocess.Popen([*adb, "logcat", "-v", "threadtime", "-T", "1"], stdout=output, stderr=subprocess.STDOUT)
                    try:
                        component = f"com.github.rosetta.dbtprobe/.DbtProbeService${role}"
                        command = " ".join(shlex.quote(part) for part in [
                            "am", "start-foreground-service", "-n", component,
                            "--es", "signal_order", order, "--es", "run_id", run_id,
                            "--ez", "cross_process", str(args.cross_process).lower(),
                        ])
                        (args.output / f"{name}-start.txt").write_text(call("shell", command) + "\n")
                        start = time.monotonic()
                        while True:
                            lines = log_path.read_text(errors="replace").splitlines()
                            own = [line for line in lines if "RosettaDbtProbe" in line and f"run_id={run_id}" in line]
                            completed = next((line for line in own if 'art_activity=PASS {"result":' in line), None)
                            if completed:
                                result = json.loads(completed[completed.index('{"result":'):])
                                if result["result"] != "PASS" or result["cross_process_write"] != args.cross_process:
                                    raise RuntimeError(f"Unexpected result: {result}")
                                results.append({"role": role, "signal_order": order, "run_id": run_id, "result": result, "line": completed})
                                (args.output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
                                print(f"{name}: PASS ({result['differential_cases']} differential cases, cross_process={args.cross_process})", flush=True)
                                break
                            if any("探针异常" in line for line in own):
                                raise RuntimeError(f"{name} failed; see {log_path}")
                            if capture.poll() is not None or time.monotonic() - start > args.timeout:
                                call("shell", "am force-stop com.github.rosetta.dbtprobe")
                                raise RuntimeError(f"{name} exited or timed out; see {log_path}")
                            time.sleep(0.2)
                    finally:
                        capture.terminate()
                        try:
                            capture.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            capture.kill()
                            capture.wait()
    finally:
        (args.output / "stop.txt").write_text(call(
            "shell", "am force-stop com.github.rosetta.dbtprobe") + "\n")


if __name__ == "__main__":
    main()
