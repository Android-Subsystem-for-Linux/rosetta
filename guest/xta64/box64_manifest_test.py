#!/usr/bin/env python3
"""Host regression test locking all 34 Box64 upstream 64-bit Linux official tests."""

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


def main() -> int:
    manifest_path = pathlib.Path(sys.argv[1])
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    tests = data.get("tests", [])
    actual = [(t["name"], t["program"], t["args"], t["reference"], t["env"]) for t in tests]
    if actual != EXPECTED_TESTS:
        print(
            f"ERROR: manifest mismatch: got {len(actual)} tests, want {len(EXPECTED_TESTS)}",
            file=sys.stderr,
        )
        for idx in range(max(len(actual), len(EXPECTED_TESTS))):
            a = actual[idx] if idx < len(actual) else None
            e = EXPECTED_TESTS[idx] if idx < len(EXPECTED_TESTS) else None
            if a != e:
                print(f"  index {idx}: got {a!r}, want {e!r}", file=sys.stderr)
        return 1
    print(f"OK: verified all {len(actual)} Box64 official 64-bit Linux tests.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
