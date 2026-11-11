"""用 NDK LLVM 解码真机实际执行的完整指令流，不读取旧引擎产物。"""

import json
from pathlib import Path
import re
import subprocess
import sys


def main():
    directory = Path(sys.argv[1])
    tools = Path(sys.argv[2])
    rows = []
    verified = {}
    for path in sorted(directory.glob("*.code")):
        code = path.read_bytes()
        assert len(code) % 4 == 0, path
        if code not in verified:
            wrapped = path.with_suffix(".object")
            subprocess.run(
                [str(tools / "llvm-objcopy"), "--input-target=binary", "--output-target=elf64-littleaarch64", str(path), str(wrapped)],
                check=True,
                capture_output=True,
            )
            result = subprocess.run(
                # 常数出口的叶槽字面量在产物里为 0；不折叠，逐字解码。
                [str(tools / "llvm-objdump"), "--disassemble-all", "--disassemble-zeroes", "--section=.data", "--triple=aarch64", str(wrapped)],
                text=True,
                capture_output=True,
                check=True,
            )
            assert not result.stderr, (path, result.stderr)
            assert "<unknown>" not in result.stdout, (path, result.stdout)
            decoded = re.findall(r"^\s*[0-9a-f]+:\s+[0-9a-f]{8}\s+", result.stdout, re.MULTILINE)
            assert len(decoded) == len(code) // 4, (path, len(decoded), len(code))
            (path.with_suffix(".disassembly")).write_text(result.stdout)
            for start in range(0, len(code), 4):
                word = int.from_bytes(code[start : start + 4], "little")
                assert word & 0xFFE0001F != 0xD4000001, (path, "raw SVC")
            verified[code] = path
        else:
            original = verified[code]
            path.with_suffix(".disassembly").write_text(
                f"Identical code bytes: {original.name}\n"
                + original.with_suffix(".disassembly").read_text()
            )
        rows.append({"file": path.name, "instructions": len(code) // 4})
    assert rows, "no actual emissions"
    (directory / "inspection.json").write_text(
        json.dumps({"llvm_decoded_all_words": True, "raw_svc_absent": True, "unique_code_blobs": len(verified), "rows": rows}, indent=2)
        + "\n"
    )


if __name__ == "__main__":
    main()
