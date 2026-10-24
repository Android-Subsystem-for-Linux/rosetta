#!/usr/bin/env python3
"""对照固定 baseline 检查 target、shard 和 GTest body 三层零回退。

    tests/upstream/compare.py <本轮>/summary.json \
        --reference-run <参考轮>/summary.json [--reference reference/pass-sets.json]

两轮都先核对固定上游策略、原 ELF 清单、分片成员和原始预算。body 的通过集合
是 completed 减去 failed；因此参考目标或 shard 已经失败时，其中原先通过的
body 仍然受到保护。参考中已通过、本轮却未计划执行的目标/shard/body 属于覆盖
缺口，不能算作零回退。退出码 0 表示通过，1 表示不通过。
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from policy import UpstreamPolicy

MINIMUM_PASS = 229
EXAMPLES = 20


def targets(summary):
    return {report['target']: report for report in summary['targets']}


def body_passes(report):
    failed = set(report['failed'])
    return set(report['expected']) & (set(report['completed']) - failed)


def layer_diff(reference_passed, current_passed, current_coverage):
    regressed = (reference_passed - current_passed) & current_coverage
    missing = reference_passed - current_coverage
    return {
        'reference': len(reference_passed),
        'current': len(current_passed),
        'regressed': sorted(regressed),
        'missing': sorted(missing),
        'new': sorted(current_passed - reference_passed),
    }


def compare_runs(reference, current):
    """Return pure three-layer diffs; policy/file verification stays in main."""
    before = targets(reference)
    after = targets(current)
    target_ref = {name for name, report in before.items() if report['rc'] == 0}
    target_now = {name for name, report in after.items() if report['rc'] == 0}
    shard_ref = {(name, shard['index']) for name, report in before.items()
                 for shard in report['shards'] if shard['rc'] == 0}
    shard_now = {(name, shard['index']) for name, report in after.items()
                 for shard in report['shards'] if shard['rc'] == 0}
    body_ref = {(name, case) for name, report in before.items() for case in body_passes(report)}
    body_now = {(name, case) for name, report in after.items() for case in body_passes(report)}
    target_coverage = set(after)
    shard_coverage = {(name, shard['index']) for name, report in after.items()
                      for shard in report['shards']}
    body_coverage = {(name, case) for name, report in after.items() for case in report['expected']}
    return {
        'target': layer_diff(target_ref, target_now, target_coverage),
        'shard': layer_diff(shard_ref, shard_now, shard_coverage),
        'body': layer_diff(body_ref, body_now, body_coverage),
    }


def key_text(layer, key):
    if layer == 'target':
        return key
    if layer == 'shard':
        return f'{key[0]}#shard{key[1]}'
    return f'{key[0]}::{key[1]}'


def print_layer(layer, diff):
    bad = not diff['regressed'] and not diff['missing']
    print(f"{layer}:参考通过 {diff['reference']},本轮通过 {diff['current']},"
          f"新增通过 {len(diff['new'])};" + ('零回退' if bad else '不通过'))
    for kind, title in (('regressed', '回退'), ('missing', '覆盖缺失')):
        values = diff[kind]
        for key in values[:EXAMPLES]:
            print(f'  {title} {key_text(layer, key)}')
        if len(values) > EXAMPLES:
            print(f'  {title}另有 {len(values) - EXAMPLES} 项')


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('summary', type=Path)
    parser.add_argument('--reference-run', required=True, type=Path,
                        help='上一轮完整 baseline 的 summary.json；逐 target/shard/body 零回退')
    parser.add_argument('--reference', type=Path,
                        default=Path(__file__).resolve().parent / 'reference' / 'pass-sets.json')
    args = parser.parse_args()

    summary = json.loads(args.summary.read_text())
    reference_summary = json.loads(args.reference_run.read_text())
    policy = UpstreamPolicy(Path(__file__).resolve().parents[2] / 'third_party/gvisor')
    try:
        frozen = policy.verify_run(args.summary.parent, summary)
        reference_frozen = policy.verify_run(args.reference_run.parent, reference_summary)
        for field in ('elf', 'rootfs_inputs'):
            if frozen[field] != reference_frozen[field]:
                raise ValueError('reference and current runs differ in ' + field)
    except (ValueError, KeyError, OSError) as error:
        print('上游执行口径核验失败: ' + str(error))
        return 1
    references = json.loads(args.reference.read_text())
    ran = targets(summary)
    passed = {target for target, report in ran.items() if report['rc'] == 0}

    formal = passed.intersection(policy.targets)
    accepted = len(formal) >= MINIMUM_PASS
    print(f'上游声明目标通过 {len(formal)}/{len(set(ran).intersection(policy.targets))}(下限 {MINIMUM_PASS})')
    print(f'补充诊断通过 {len(passed - set(policy.targets))}/{len(set(ran) - set(policy.targets))}')
    for name, names in references.items():
        names = set(names)
        missing = sorted(names - set(ran))
        regressed = sorted(target for target in names if target in ran and target not in passed)
        status = '零回退' if not missing and not regressed else '不通过'
        print(f'{name}({len(names)} 项):{status}')
        for target in regressed:
            print(f'  回退 {target}')
        for target in missing:
            print(f'  未运行 {target}')
        accepted = accepted and not missing and not regressed

    print('逐层参考:' + str(args.reference_run))
    diffs = compare_runs(reference_summary, summary)
    for layer, diff in diffs.items():
        print_layer(layer, diff)
        accepted = accepted and not diff['regressed'] and not diff['missing']
    failed = sorted(set(ran) - passed)
    if failed:
        print('本轮失败:' + ' '.join(failed))
    print('结论:' + ('通过' if accepted else '不通过'))
    return 0 if accepted else 1


if __name__ == '__main__':
    sys.exit(main())
