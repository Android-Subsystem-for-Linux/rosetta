#!/usr/bin/env python3
"""对照历史通过集合检查一轮 baseline 的 summary.json。

    tests/upstream/compare.py <结果目录>/summary.json [--reference reference/pass-sets.json]

验收标准见 docs/development/validation.md:至少 229 项通过,且对每个参考
通过集合逐项零回退。参考集合里本轮没有运行的目标单列为覆盖缺口,同样不能
通过。退出码 0 表示通过,1 表示不通过。
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from policy import UpstreamPolicy

MINIMUM_PASS = 229


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('summary', type=Path)
    parser.add_argument('--reference', type=Path,
                        default=Path(__file__).resolve().parent / 'reference' / 'pass-sets.json')
    args = parser.parse_args()

    summary = json.loads(args.summary.read_text())
    policy = UpstreamPolicy(Path(__file__).resolve().parents[2] / 'third_party/gvisor')
    try:
        policy.verify_run(args.summary.parent, summary)
    except (ValueError, KeyError, OSError) as error:
        print('上游执行口径核验失败: ' + str(error))
        return 1
    references = json.loads(args.reference.read_text())
    ran = {report['target']: report for report in summary['targets']}
    passed = {target for target, report in ran.items() if report['rc'] == 0}

    formal = passed.intersection(policy.targets)
    accepted = len(formal) >= MINIMUM_PASS
    print(f'上游声明目标通过 {len(formal)}/{len(set(ran).intersection(policy.targets))}(下限 {MINIMUM_PASS})')
    print(f'补充诊断通过 {len(passed - set(policy.targets))}/{len(set(ran) - set(policy.targets))}')
    for name, targets in references.items():
        missing = sorted(set(targets) - set(ran))
        regressed = sorted(target for target in targets if target in ran and target not in passed)
        status = '零回退' if not missing and not regressed else '不通过'
        print(f'{name}({len(targets)} 项):{status}')
        for target in regressed:
            print(f'  回退 {target}')
        for target in missing:
            print(f'  未运行 {target}')
        accepted = accepted and not missing and not regressed
    failed = sorted(set(ran) - passed)
    if failed:
        print('本轮失败:' + ' '.join(failed))
    print('结论:' + ('通过' if accepted else '不通过'))
    return 0 if accepted else 1


if __name__ == '__main__':
    sys.exit(main())
