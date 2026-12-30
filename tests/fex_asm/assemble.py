#!/usr/bin/env python3
"""Declaratively assemble FEX-Emu unittests/{ASM,32Bit_ASM} with NASM and pack corpus metadata."""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import pathlib
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from typing import Any

# Mirror FEX Scripts/json_config_parse.py Register/HostFeature definitions strictly.
_VALID_REGS = frozenset(
    {
        "NONE",
        "ALL",
        "RIP",
        "RAX",
        "RBX",
        "RCX",
        "RDX",
        "RSI",
        "RDI",
        "RBP",
        "RSP",
        "R8",
        "R9",
        "R10",
        "R11",
        "R12",
        "R13",
        "R14",
        "R15",
        "XMM0",
        "XMM1",
        "XMM2",
        "XMM3",
        "XMM4",
        "XMM5",
        "XMM6",
        "XMM7",
        "XMM8",
        "XMM9",
        "XMM10",
        "XMM11",
        "XMM12",
        "XMM13",
        "XMM14",
        "XMM15",
        "GS",
        "FS",
        "MM0",
        "MM1",
        "MM2",
        "MM3",
        "MM4",
        "MM5",
        "MM6",
        "MM7",
        "MM8",
    }
)

_VALID_FEATURES = frozenset(
    {
        "3DNOW",
        "SSE4A",
        "AVX",
        "RAND",
        "SHA",
        "CLZERO",
        "BMI1",
        "BMI2",
        "CLWB",
        "LINUX",
        "AES256",
        "AFP",
        "SSSE3",
        "SSE4.1",
        "SSE4.2",
        "AES",
        "PCLMUL",
        "MOVBE",
        "ADX",
        "XSAVE",
        "RDPID",
        "CLFLOPT",
        "FSGSBASE",
        "EMMI",
        "AVX_VNNI",
        "SERIALIZE",
        "AVX_NE_CONVERT",
        "AVX_VNNI_INT8",
        "AVX_VNNI_INT16",
        "AVX_IFMA",
        "SHA512",
    }
)

_HEADER_64 = "BITS 64\n"
_HEADER_32 = "BITS 32\norg 10000h\nmov eax, 0x17\nmov ds, ax\nmov es, ax\n"


@dataclass(frozen=True)
class AsmCase:
    rel_path: str
    is_64bit: bool
    code: bytes
    disabled: bool
    x87_reduced_precision: bool
    host_features: list[str]
    abi: str
    stack_size: int
    entry_point: int
    match_regs: list[str]
    ignore_regs: list[str]
    memory_regions: list[tuple[int, int]]
    memory_data: list[tuple[int, bytes]]
    reg_data: dict[str, list[int]]
    env: dict[str, str]


def _parse_hexstring(value: str) -> bytes:
    """Parse FEX MemoryData hex strings (space-separated tokens, each little-endian)."""
    out = bytearray()
    for token in value.split(" "):
        if not token:
            continue
        num = token[2:] if token.startswith(("0x", "0X")) else token
        while num:
            out.append(int(num[-2:], 16))
            num = num[:-2]
    return bytes(out)


def _as_str_list(raw: Any) -> list[str]:
    if isinstance(raw, str):
        return [raw.upper()]
    if isinstance(raw, list):
        return [str(item).upper() for item in raw]
    raise ValueError(f"expected string or list, got {type(raw).__name__}")


def _parse_config(asm_path: pathlib.Path, default_64bit: bool) -> dict[str, Any]:
    text = asm_path.read_text(encoding="utf-8")
    parts = text.split("%ifdef CONFIG")
    if len(parts) < 2:
        raise ValueError(f"{asm_path}: missing %ifdef CONFIG block")
    end_parts = parts[1].split("%endif")
    if len(end_parts) < 2:
        raise ValueError(f"{asm_path}: unterminated %ifdef CONFIG block")
    raw_cfg: dict[str, Any] = json.loads(end_parts[0].strip())
    cfg = {k.upper(): v for k, v in raw_cfg.items()}

    mode = str(cfg.get("MODE", "64BIT" if default_64bit else "32BIT")).upper()
    if mode not in ("32BIT", "64BIT"):
        raise ValueError(f"{asm_path}: invalid Mode '{mode}'")
    is_64bit = mode == "64BIT"

    abi = str(cfg.get("ABI", "SYSTEMV")).upper()
    if abi not in ("SYSTEMV", "WIN64", "NONE"):
        raise ValueError(f"{asm_path}: invalid ABI '{abi}'")

    host_features: list[str] = []
    for feat in cfg.get("HOSTFEATURES", []):
        name = str(feat).upper()
        if name not in _VALID_FEATURES:
            raise ValueError(f"{asm_path}: invalid HostFeature '{name}'")
        if name not in host_features:
            host_features.append(name)

    match_regs = _as_str_list(cfg["MATCH"]) if "MATCH" in cfg else []
    ignore_regs = _as_str_list(cfg["IGNORE"]) if "IGNORE" in cfg else []
    for reg in match_regs + ignore_regs:
        if reg not in _VALID_REGS:
            raise ValueError(f"{asm_path}: invalid Match/Ignore register '{reg}'")

    stack_size = int(str(cfg["STACKSIZE"]), 0) if "STACKSIZE" in cfg else 4096
    entry_point = int(str(cfg["ENTRYPOINT"]), 0) if "ENTRYPOINT" in cfg else 1
    if entry_point == 0:
        raise ValueError(f"{asm_path}: invalid EntryPoint 0")

    memory_regions = sorted((int(k, 0), int(v, 0)) for k, v in cfg.get("MEMORYREGIONS", {}).items())
    memory_data = sorted(
        (int(k, 0), _parse_hexstring(str(v))) for k, v in cfg.get("MEMORYDATA", {}).items()
    )

    reg_data: dict[str, list[int]] = {}
    for k, v in sorted(cfg.get("REGDATA", {}).items()):
        reg = k.upper()
        if reg not in _VALID_REGS:
            raise ValueError(f"{asm_path}: invalid RegData register '{reg}'")
        vals = v if isinstance(v, list) else [v]
        reg_data[reg] = [int(str(x), 0) for x in vals]

    env = {str(k): str(v) for k, v in sorted(cfg.get("ENV", {}).items())}
    return {
        "is_64bit": is_64bit,
        "abi": abi,
        "host_features": host_features,
        "stack_size": stack_size,
        "entry_point": entry_point,
        "match_regs": match_regs,
        "ignore_regs": ignore_regs,
        "memory_regions": memory_regions,
        "memory_data": memory_data,
        "reg_data": reg_data,
        "env": env,
    }


def _load_disabled_set(paths: list[pathlib.Path]) -> set[str]:
    disabled: set[str] = set()
    for path in paths:
        is_32 = "32Bit_ASM" in path.parts
        prefix = "32Bit_ASM/" if is_32 else "ASM/"
        for raw in path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            # Upstream Disabled_Tests entries look like `Test_Primary/Primary_E8.asm`
            # or `Test_32Bit_X87/D9_F9.asm` or `FEX_bugs/XeSS_quadratic.asm`.
            if line.startswith("Test_32Bit_"):
                rel = "32Bit_ASM/" + line.removeprefix("Test_32Bit_")
            elif line.startswith("Test_"):
                rel = prefix + line.removeprefix("Test_")
            else:
                rel = prefix + line
            disabled.add(rel)
    return disabled


def _assemble_one(
    nasm: pathlib.Path,
    asm_path: pathlib.Path,
    rel_path: str,
    default_64bit: bool,
    inc64_dir: pathlib.Path,
    disabled_set: set[str],
    tmp_root: pathlib.Path,
) -> AsmCase:
    cfg = _parse_config(asm_path, default_64bit)
    header = _HEADER_64 if default_64bit else _HEADER_32
    src_text = asm_path.read_text(encoding="utf-8")
    wrapped = header + src_text
    if not wrapped.endswith("\n"):
        wrapped += "\n"
    wrapped += "ret\n"

    stem = rel_path.replace("/", "__")
    tmp_asm = tmp_root / f"{stem}.asm"
    tmp_bin = tmp_root / f"{stem}.bin"
    tmp_asm.write_text(wrapped, encoding="utf-8")

    cmd = [str(nasm)]
    if default_64bit:
        cmd.extend(["-i", str(inc64_dir) + "/"])
    cmd.extend(["-i", str(asm_path.parent) + "/", str(tmp_asm), "-o", str(tmp_bin)])

    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"nasm failed on {rel_path} (rc={proc.returncode}):\n{proc.stderr}\n{proc.stdout}"
        )
    code = tmp_bin.read_bytes()
    x87_reduced = "/X87_F64/" in f"/{rel_path}" or cfg["env"].get("FEX_X87REDUCEDPRECISION") == "1"
    return AsmCase(
        rel_path=rel_path,
        is_64bit=cfg["is_64bit"],
        code=code,
        disabled=rel_path in disabled_set,
        x87_reduced_precision=x87_reduced,
        host_features=cfg["host_features"],
        abi=cfg["abi"],
        stack_size=cfg["stack_size"],
        entry_point=cfg["entry_point"],
        match_regs=cfg["match_regs"],
        ignore_regs=cfg["ignore_regs"],
        memory_regions=cfg["memory_regions"],
        memory_data=cfg["memory_data"],
        reg_data=cfg["reg_data"],
        env=cfg["env"],
    )


def _rel_under_unittests(path: pathlib.Path) -> tuple[str, bool]:
    parts = path.parts
    if "unittests" not in parts:
        raise ValueError(f"unexpected FEX path without unittests/: {path}")
    idx = parts.index("unittests")
    rel = "/".join(parts[idx + 1 :])
    if rel.startswith("ASM/"):
        return rel, True
    if rel.startswith("32Bit_ASM/"):
        return rel, False
    raise ValueError(f"unexpected FEX ASM path: {path}")


def _write_bundle(
    cases: list[AsmCase],
    out_bin: pathlib.Path,
    out_manifest: pathlib.Path,
) -> None:
    code_blob = bytearray()
    manifest_entries: list[dict[str, Any]] = []
    for c in cases:
        offset = len(code_blob)
        code_blob.extend(c.code)
        manifest_entries.append(
            {
                "name": c.rel_path,
                "is_64bit": c.is_64bit,
                "code_offset": offset,
                "code_len": len(c.code),
                "disabled": c.disabled,
                "x87_reduced_precision": c.x87_reduced_precision,
                "host_features": c.host_features,
                "abi": c.abi,
                "stack_size": c.stack_size,
                "entry_point": c.entry_point,
                "match_regs": c.match_regs,
                "ignore_regs": c.ignore_regs,
                "memory_regions": [[addr, size] for addr, size in c.memory_regions],
                "memory_data": [[addr, data.hex()] for addr, data in c.memory_data],
                "reg_data": c.reg_data,
                "env": c.env,
            }
        )

    out_bin.parent.mkdir(parents=True, exist_ok=True)
    out_bin.write_bytes(code_blob)
    out_manifest.write_text(
        json.dumps({"version": 1, "cases": manifest_entries}, separators=(",", ":")) + "\n",
        encoding="utf-8",
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Assemble FEX ASM corpus into a packed bundle.")
    parser.add_argument("--nasm", required=True, type=pathlib.Path)
    parser.add_argument("--out-bin", required=True, type=pathlib.Path)
    parser.add_argument("--out-manifest", required=True, type=pathlib.Path)
    parser.add_argument("--includes-dir-marker", required=True, type=pathlib.Path)
    parser.add_argument("--disabled-list", action="append", default=[], type=pathlib.Path)
    parser.add_argument("--asm-list", required=True, type=pathlib.Path)
    args = parser.parse_args(argv)

    inc64_dir = args.includes_dir_marker.parent
    disabled_set = _load_disabled_set(args.disabled_list)
    asm_paths = [
        pathlib.Path(line.strip())
        for line in args.asm_list.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    items = sorted(
        ((_rel_under_unittests(p)[0], _rel_under_unittests(p)[1], p) for p in asm_paths),
        key=lambda item: item[0],
    )

    workers = min(32, max(1, os.cpu_count() or 4))
    with tempfile.TemporaryDirectory(prefix="fex-nasm-") as tmp:
        tmp_root = pathlib.Path(tmp)
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
            futures = [
                pool.submit(
                    _assemble_one,
                    args.nasm,
                    path,
                    rel,
                    is_64,
                    inc64_dir,
                    disabled_set,
                    tmp_root,
                )
                for rel, is_64, path in items
            ]
            cases: list[AsmCase] = []
            errors: list[str] = []
            for fut in futures:
                try:
                    cases.append(fut.result())
                except Exception as exc:
                    errors.append(str(exc))

    if errors:
        sys.stderr.write(f"FAILED to assemble {len(errors)}/{len(items)} FEX ASM files:\n")
        for err in errors[:25]:
            sys.stderr.write(f"  {err}\n")
        return 1

    cases.sort(key=lambda c: c.rel_path)

    # Verify every disabled entry matched a real file (catch path-normalization typos).
    known_rels = {c.rel_path for c in cases}
    unmatched_disabled = sorted(disabled_set - known_rels)
    if unmatched_disabled:
        sys.stderr.write(f"ERROR: unmatched Disabled_Tests entries: {unmatched_disabled}\n")
        return 1

    _write_bundle(cases, args.out_bin, args.out_manifest)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
