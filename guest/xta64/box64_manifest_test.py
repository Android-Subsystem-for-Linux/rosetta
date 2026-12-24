#!/usr/bin/env python3
"""Host regression test locking all 34 64-bit and 24 32-bit Box64 upstream Linux official tests."""

from __future__ import annotations

import json
import pathlib
import sys

EXPECTED_TESTS = [
    ("bootSyscall", "tests/test01", [], "tests/ref01.txt", []),
    ("bootSyscallC", "tests/test02", [], "tests/ref02.txt", []),
    ("printf", "tests/test03", [], "tests/ref03.txt", []),
    ("args", "tests/test04", ["yeah"], "tests/ref04.txt", []),
    ("maths1", "tests/test05", ["7"], "tests/ref05.txt", []),
    ("threadsStart", "tests/test06", [], "tests/ref06.txt", []),
    ("trig", "tests/test07", [], "tests/ref07.txt", []),
    ("pi", "tests/test08", [], "tests/ref08.txt", []),
    ("fork", "tests/test09", [], "tests/ref09.txt", []),
    (
        "cppThreads_nocosim",
        "tests/test10",
        [],
        "tests/ref10.txt",
        ["BOX64_LD_LIBRARY_PATH=/box64/x64lib"],
    ),
    ("tlsData", "tests/test11", [], "tests/ref11.txt", []),
    ("fpu", "tests/test12", [], "tests/ref12.txt", []),
    ("contexts", "tests/test13", [], "tests/ref13.txt", []),
    ("linkingIndirectNoversion", "tests/test15", [], "tests/ref15.txt", []),
    ("sse_asm", "tests/test16", [], "tests/ref16.txt", ["BOX64_DYNAREC_FASTROUND=0"]),
    (
        "sse_intrinsics",
        "tests/test17",
        [],
        "tests/ref17.txt",
        ["BOX64_DYNAREC_FASTNAN=0", "BOX64_DYNAREC_FASTROUND=0"],
    ),
    ("aes", "tests/test18", [], "tests/ref18.txt", []),
    ("backtrace", "tests/test19", [], "tests/ref19.txt", []),
    ("irelative_reloc", "tests/test20", [], "tests/ref20.txt", []),
    ("longjumpInSignals_nocosim", "tests/test21", [], "tests/ref21.txt", []),
    ("x87", "tests/test22", [], "tests/ref22.txt", ["BOX64_DYNAREC_FASTROUND=0"]),
    ("pshufb", "tests/test23", [], "tests/ref23.txt", []),
    ("bswap", "tests/test24", [], "tests/ref24.txt", []),
    ("x87cache", "tests/test25", [], "tests/ref25.txt", []),
    ("feround", "tests/test26", [], "tests/ref26.txt", ["BOX64_SYNC_ROUNDING=1"]),
    ("sse4_2", "tests/test27", [], "tests/ref27.txt", []),
    ("shaext", "tests/test28", [], "tests/ref28.txt", []),
    ("lock", "tests/test29", [], "tests/ref29.txt", []),
    (
        "avx_intrinsics",
        "tests/test30",
        [],
        "tests/ref30.txt",
        [
            "BOX64_DYNAREC_FASTNAN=0",
            "BOX64_DYNAREC_FASTROUND=0",
            "BOX64_AVX=2",
            "BOX64_DYNAREC_CALLRET=0",
        ],
    ),
    ("fpu_rounding", "tests/test31", [], "tests/ref31.txt", ["BOX64_DYNAREC_FASTROUND=0"]),
    ("x87pc", "tests/test32", [], "tests/ref32.txt", ["BOX64_DYNAREC_X87DOUBLE=2"]),
    ("Boundary", "tests/test33", [], "tests/ref33.txt", []),
    ("mmx", "tests/test34", [], "tests/ref34.txt", []),
    ("xsave_xrstor", "tests/test35", [], "tests/ref35.txt", []),
]

EXPECTED_TESTS_32 = [
    ("bootSyscall_32bits", "tests32/test01", [], "tests32/ref01.txt", []),
    ("bootSyscallC_32bits", "tests32/test02", [], "tests32/ref02.txt", []),
    ("printf_32bits", "tests32/test03", [], "tests32/ref03.txt", []),
    ("args_32bits", "tests32/test04", ["yeah"], "tests32/ref04.txt", []),
    ("maths1_32bits", "tests32/test05", ["7"], "tests32/ref05.txt", []),
    ("threadsStart_32bits", "tests32/test06", [], "tests32/ref06.txt", []),
    ("trig_32bits", "tests32/test07", [], "tests32/ref07.txt", []),
    ("pi_32bits", "tests32/test08", [], "tests32/ref08.txt", []),
    ("fork_32bits", "tests32/test09", [], "tests32/ref09.txt", []),
    (
        "cppThreads_32bits_nocosim",
        "tests32/test10",
        [],
        "tests32/ref10.txt",
        ["BOX64_LD_LIBRARY_PATH=/box64/x86lib"],
    ),
    ("tlsData_32bits", "tests32/test11", [], "tests32/ref11.txt", []),
    ("fpu_32bits", "tests32/test12", [], "tests32/ref12.txt", []),
    ("contexts_32bits", "tests32/test13", [], "tests32/ref13.txt", []),
    ("conditionalThreads_32bits_nocosim", "tests32/test14", [], "tests32/ref14.txt", []),
    ("linkingIndirectNoversion_32bits", "tests32/test15", [], "tests32/ref15.txt", []),
    ("linkingIndirectVersion_32bits", "tests32/test16", [], "tests32/ref16.txt", []),
    (
        "sse_32bits",
        "tests32/test17",
        [],
        "tests32/ref17.txt",
        ["BOX64_DYNAREC_FASTNAN=0", "BOX64_DYNAREC_FASTROUND=0"],
    ),
    ("longjumpInSignals_32bits_nocosim", "tests32/test18", [], "tests32/ref18.txt", []),
    ("x87_32bits", "tests32/test19", [], "tests32/ref19.txt", ["BOX64_DYNAREC_FASTROUND=0"]),
    ("idiv_32bits", "tests32/test20", [], "tests32/ref20.txt", []),
    ("multiple_dlopen_32bits", "tests32/test21", [], "tests32/ref21.txt", []),
    ("bswap_32bits", "tests32/test23", [], "tests32/ref23.txt", []),
    ("arpl_32bits", "tests32/test27", [], "tests32/ref27.txt", []),
    ("mmx_32bits", "tests32/test28", [], "tests32/ref28.txt", []),
]


def _check_manifest(
    manifest_path: pathlib.Path,
    expected: list[tuple[str, str, list[str], str, list[str]]],
    label: str,
) -> int:
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    tests = data.get("tests", [])
    actual = [(t["name"], t["program"], t["args"], t["reference"], t["env"]) for t in tests]
    if actual != expected:
        print(
            f"ERROR: {label} manifest mismatch: got {len(actual)} tests, want {len(expected)}",
            file=sys.stderr,
        )
        for idx in range(max(len(actual), len(expected))):
            a = actual[idx] if idx < len(actual) else None
            e = expected[idx] if idx < len(expected) else None
            if a != e:
                print(f"  index {idx}: got {a!r}, want {e!r}", file=sys.stderr)
        return 1
    print(f"OK: verified all {len(actual)} Box64 official {label} Linux tests.")
    return 0


def main() -> int:
    if len(sys.argv) < 3:
        print("usage: box64_manifest_test.py <manifest64.json> <manifest32.json>", file=sys.stderr)
        return 2
    rc64 = _check_manifest(pathlib.Path(sys.argv[1]), EXPECTED_TESTS, "64-bit")
    rc32 = _check_manifest(pathlib.Path(sys.argv[2]), EXPECTED_TESTS_32, "32-bit")
    return 1 if (rc64 or rc32) else 0


if __name__ == "__main__":
    raise SystemExit(main())
