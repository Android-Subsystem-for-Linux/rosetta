"""Extracts Prefab C/C++ headers and a static library from an Android AAR archive."""

from __future__ import annotations

import os
import sys
import zipfile


def main() -> None:
    if len(sys.argv) != 7:
        raise RuntimeError(
            "usage: extract_aar_prefab.py <aar> <module_name> <abi> <lib_name> <out_inc> <out_lib>"
        )
    aar_path, module_name, abi, lib_name, out_inc, out_lib = sys.argv[1:7]
    inc_prefix = f"prefab/modules/{module_name}/include/"
    lib_entry = f"prefab/modules/{module_name}/libs/android.{abi}/{lib_name}"

    os.makedirs(out_inc, exist_ok=True)
    found_lib = False
    header_count = 0

    with zipfile.ZipFile(aar_path, "r") as zf:
        for info in zf.infolist():
            name = info.filename
            if name == lib_entry:
                os.makedirs(os.path.dirname(out_lib), exist_ok=True)
                with open(out_lib, "wb") as f:
                    f.write(zf.read(info))
                found_lib = True
            elif name.startswith(inc_prefix) and not info.is_dir():
                rel = name[len(inc_prefix) :]
                if not rel or rel.startswith("/") or ".." in rel.split("/"):
                    raise RuntimeError(f"unsafe prefab header path: {name}")
                dst = os.path.join(out_inc, rel)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                with open(dst, "wb") as f:
                    f.write(zf.read(info))
                header_count += 1

    if not found_lib:
        raise RuntimeError(f"prefab static lib not found in AAR: {lib_entry}")
    if header_count == 0:
        raise RuntimeError(f"no prefab headers found in AAR under: {inc_prefix}")


if __name__ == "__main__":
    main()
