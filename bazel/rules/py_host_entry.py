"""Standard py_binary entrypoint populating PY_LAUNCHER_CONTEXT from runfiles."""

from __future__ import annotations

import json
import os
import runpy
import sys

from python.runfiles import runfiles

_CONFIG_PREFIX = "PY_HOST_CONFIG_"
_DATA_PREFIX = "PY_HOST_DATA_"


def main() -> int:
    entry_module = os.environ.get("PY_HOST_ENTRY_MODULE", "")
    if not entry_module:
        print("ERROR: PY_HOST_ENTRY_MODULE must be set", file=sys.stderr)
        return 2

    rf = runfiles.Create()
    if rf is None:
        print("ERROR: unable to initialize Bazel runfiles", file=sys.stderr)
        return 2

    config: dict[str, str] = {}
    data_paths: dict[str, str] = {}
    for key, value in os.environ.items():
        if key.startswith(_CONFIG_PREFIX):
            config[key[len(_CONFIG_PREFIX) :]] = value
        elif key.startswith(_DATA_PREFIX):
            resolved = rf.Rlocation(value)
            if not resolved:
                print(f"ERROR: unable to resolve Bazel runfile path: {value}", file=sys.stderr)
                return 2
            data_paths[key[len(_DATA_PREFIX) :]] = os.path.abspath(resolved)

    runfiles_dir = rf.EnvVars().get("RUNFILES_DIR", os.environ.get("RUNFILES_DIR", ""))
    os.environ["PY_LAUNCHER_CONTEXT"] = json.dumps(
        {
            "config": config,
            "data_paths": data_paths,
            "runfiles_dir": runfiles_dir,
        }
    )

    sys.argv = [entry_module, *sys.argv[1:]]
    runpy.run_module(entry_module, run_name="__main__", alter_sys=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
