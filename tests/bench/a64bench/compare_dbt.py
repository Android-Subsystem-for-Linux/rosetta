#!/usr/bin/env python3
"""核对相同 ELF 的原生/容器 DBT JSONL,汇总首轮与后三轮中位数。"""
import argparse
import json
import statistics
from pathlib import Path

KERNELS = {
    "cpu_int", "rmw_run", "rmw_adds", "rmw_regoffset", "simd_regoffset",
    "sp_dense", "ibranch_mono", "ibranch_poly4", "callret", "call_tree", "call_chain",
    "cold_blocks",
}


def read(path: Path) -> dict:
    records = {}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            # adb 或容器控制面附加的非 JSON 行不属于测量记录。
            if line.lstrip().startswith('{"suite":"dbt"'):
                raise ValueError(f"{path}:{number}: 测量 JSON 损坏")
            continue
        if not isinstance(record, dict) or record.get("suite") != "dbt":
            continue
        name = record.get("kernel")
        if name not in KERNELS:
            raise ValueError(f"{path}:{number}: 未知性能核 {name}")
        for field in ("pass", "iterations", "ns", "checksum"):
            if type(record.get(field)) is not int:
                raise ValueError(f"{path}:{number}: {field} 不是整数")
        if record["pass"] not in range(1, 5) or record["iterations"] <= 0 or record["ns"] <= 0:
            raise ValueError(f"{path}:{number}: 轮次、迭代数或计时非法")
        if not 0 <= record["checksum"] < 1 << 64:
            raise ValueError(f"{path}:{number}: 校验值超出 u64")
        key = (name, record["pass"])
        if key in records:
            raise ValueError(f"{path}:{number}: 重复测量 {key}")
        records[key] = record
    expected = {(name, turn) for name in KERNELS for turn in range(1, 5)}
    if missing := expected - records.keys():
        raise ValueError(f"{path}: 缺少测量 {sorted(missing)}")
    return records


def compare(native: dict, guest: dict) -> str:
    lines = [
        "| 核 | 迭代数 | 原生热态 ns/次 | 容器热态 ns/次 | 热态倍数 | 首轮倍数 |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for name in sorted(KERNELS):
        records = [table[name, turn] for table in (native, guest) for turn in range(1, 5)]
        if len({record["iterations"] for record in records}) != 1:
            raise ValueError(f"{name}: 两侧轮次或迭代数不一致")
        if len({record["checksum"] for record in records}) != 1:
            raise ValueError(f"{name}: 校验值不一致,不能比较性能")
        iterations = records[0]["iterations"]
        native_ns = statistics.median(native[name, turn]["ns"] for turn in range(2, 5))
        guest_ns = statistics.median(guest[name, turn]["ns"] for turn in range(2, 5))
        first_ratio = guest[name, 1]["ns"] / native[name, 1]["ns"]
        lines.append(
            f"| {name} | {iterations} | {native_ns / iterations:.3f} | "
            f"{guest_ns / iterations:.3f} | {guest_ns / native_ns:.3f}x | {first_ratio:.3f}x |"
        )
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native", type=Path)
    parser.add_argument("guest", type=Path)
    args = parser.parse_args()
    try:
        print(compare(read(args.native), read(args.guest)))
    except (ValueError, OSError) as error:
        parser.exit(1, f"性能对账失败: {error}\n")


if __name__ == "__main__":
    main()
