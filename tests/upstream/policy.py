"""Resolve syscall execution policy from the exact, unmodified gVisor release."""
import ast
import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path
import xml.etree.ElementTree as ET


class UpstreamPolicy:
    RELEASE = 'release-20261005.0'
    COMMIT = '97e8e896904cb364319cd9758241d3f0bd27a6f4'
    BAZEL_VERSION = '8.3.1'
    TIMEOUT_SECONDS = {'short': 60, 'moderate': 300, 'long': 900, 'eternal': 3600}
    SIZE_TIMEOUT = {'small': 'short', 'medium': 'moderate', 'large': 'long', 'enormous': 'eternal'}
    SOURCES = ('test/syscalls/BUILD', 'test/syscalls/linux/BUILD', '.bazelrc',
               'test/runner/defs.bzl', 'test/runner/main.go',
               'test/runner/gtest/gtest.go', 'tools/defs.bzl', 'tools/bazeldefs/defs.bzl',
               'tools/bazeldefs/platforms.bzl', 'pkg/test/testutil/testutil.go',
               'images/default/bazelversion')

    def __init__(self, repository):
        self.source = {
            name: subprocess.check_output(['git', '-C', str(repository), 'show', self.COMMIT + ':' + name],
                                          text=True)
            for name in self.SOURCES
        }
        if self.source['images/default/bazelversion'].strip() != self.BAZEL_VERSION:
            raise ValueError('unexpected upstream Bazel version')
        self.binaries = set()
        for node in ast.parse(self.source['test/syscalls/linux/BUILD']).body:
            if (isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)
                    and isinstance(node.value.func, ast.Name) and node.value.func.id == 'cc_binary'):
                name = next(ast.literal_eval(keyword.value) for keyword in node.value.keywords
                            if keyword.arg == 'name')
                if name.endswith('_test'):
                    if name in self.binaries:
                        raise ValueError('duplicate syscall binary: ' + name)
                    self.binaries.add(name)
        tools = ast.parse(self.source['tools/bazeldefs/defs.bzl'])
        constants = {node.targets[0].id: ast.literal_eval(node.value) for node in tools.body
                     if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)
                     and node.targets[0].id in ('more_shards', 'most_shards')}
        macros = ast.parse(self.source['test/runner/defs.bzl'])
        defaults = {}
        for node in macros.body:
            if isinstance(node, ast.FunctionDef) and node.name in ('syscall_test', 'syscall_test_variants'):
                defaults[node.name] = {arg.arg: ast.literal_eval(value)
                                       for arg, value in zip(node.args.args[-len(node.args.defaults):],
                                                             node.args.defaults)}
        self.targets = {}
        for node in ast.parse(self.source['test/syscalls/BUILD']).body:
            if not isinstance(node, ast.Expr) or not isinstance(node.value, ast.Call):
                raise ValueError('unsupported upstream BUILD statement')
            call = node.value
            if not isinstance(call.func, ast.Name):
                raise ValueError('unsupported upstream BUILD call')
            if call.func.id in ('load', 'package'):
                continue
            if call.func.id != 'syscall_test' or call.args:
                raise ValueError('unsupported upstream syscall declaration')
            values = {}
            for keyword in call.keywords:
                if keyword.arg in ('test', 'size', 'timeout', 'shard_count', 'one_sandbox',
                                   'add_directfs', 'overlay', 'nftables'):
                    values[keyword.arg] = (constants[keyword.value.id] if isinstance(keyword.value, ast.Name)
                                           else ast.literal_eval(keyword.value))
            target = values['test'].split(':')[1]
            if target in self.targets:
                raise ValueError('duplicate syscall declaration: ' + target)
            size = values.get('size', defaults['syscall_test']['size'])
            explicit = values.get('timeout', defaults['syscall_test_variants']['timeout'])
            timeout = explicit if explicit is not None else self.SIZE_TIMEOUT[size]
            shards = values.get('shard_count', 1)
            if not isinstance(shards, int) or shards < 1:
                raise ValueError('invalid shard_count: ' + target)
            variant = '_runsc_systrap'
            for option, suffix in (('overlay', '_overlay'), ('add_directfs', '_directfs'),
                                   ('nftables', '_nftables')):
                if values.get(option, defaults['syscall_test'][option]):
                    variant += suffix
            self.targets[target] = {
                'label': '//test/syscalls:' + target + variant,
                'declaration': 'test/syscalls/BUILD:' + str(node.lineno),
                'size': size, 'timeout': timeout, 'timeout_explicit': explicit is not None,
                'timeout_seconds': self.TIMEOUT_SECONDS[timeout], 'shard_count': shards,
                'one_sandbox': values.get('one_sandbox', defaults['syscall_test']['one_sandbox']),
                'budget_source': 'upstream',
            }

    def freeze(self):
        return {'release': self.RELEASE, 'commit': self.COMMIT, 'bazel_version': self.BAZEL_VERSION,
                'timeout_seconds': self.TIMEOUT_SECONDS,
                'timeout_reference': 'https://bazel.build/reference/test-encyclopedia',
                'source_sha256': {path: hashlib.sha256(text.encode()).hexdigest()
                                  for path, text in self.source.items()},
                'binary_targets': sorted(self.binaries), 'targets': self.targets}

    def verify_bazel(self, path, binaries=None):
        if binaries is not None:
            names = {name for name in binaries.read_text().splitlines() if name.endswith('_test')}
            if names != self.binaries:
                raise ValueError('Bazel binary inventory differs from the fixed release')
        rules = {rule.attrib['name']: rule for rule in ET.parse(path).getroot().findall('rule')}
        for target, policy in self.targets.items():
            rule = rules[policy['label']]
            attributes = {entry.attrib.get('name'): entry for entry in rule}
            for field in ('size', 'timeout', 'shard_count'):
                actual = attributes[field].attrib['value']
                if field == 'shard_count':
                    actual = max(1, int(actual))
                if actual != policy[field]:
                    raise ValueError(f'{target}: Bazel {field}={actual}, resolved {policy[field]}')
            arguments = [entry.attrib['value'] for entry in attributes['runner_args']]
            if '--one-sandbox=' + str(policy['one_sandbox']) not in arguments:
                raise ValueError(target + ': Bazel one-sandbox differs')
        return len(self.targets)

    def verify_run(self, directory, summary):
        frozen = json.loads((directory / 'freeze.json').read_text())
        if frozen.get('execution_policy') != self.freeze():
            raise ValueError('execution policy is missing or differs from the fixed release')
        if frozen['jobs'] != 2 or frozen['gtest_filter'] or frozen['kind'] != 'upstream':
            raise ValueError('formal baseline requires Jobs2, no GTest filter, and upstream inputs')
        if set(frozen['targets']) != self.binaries or set(frozen['elf']) != self.binaries:
            raise ValueError('formal baseline requires every original syscall binary')
        if summary['apk'] != frozen['apk'] or summary['runsc'] != frozen['runsc']:
            raise ValueError('result installation differs from freeze.json')
        names = [report['target'] for report in summary['targets']]
        if sorted(names) != sorted(frozen['targets']) or len(set(names)) != len(names):
            raise ValueError('target coverage differs from freeze.json')
        for report in summary['targets']:
            target = report['target']
            policy = frozen['target_policy'][target]
            if target in self.targets:
                if policy != self.targets[target]:
                    raise ValueError(target + ': upstream policy was overridden')
            elif policy['budget_source'] != 'supplemental-explicit' or policy['timeout_seconds'] <= 0:
                raise ValueError(target + ': missing explicit supplemental diagnostic budget')
            if report['policy'] != policy:
                raise ValueError(target + ': result policy differs from frozen input')
            plan = json.loads((directory / 'logs' / target / 'plan.json').read_text())
            resolved = self.plan(target, policy, plan['discovered'])
            if plan['shards'] != resolved['shards'] or plan['discovery_sha256'] != resolved['discovery_sha256']:
                raise ValueError(target + ': shard membership differs from upstream discovery indices')
            shards = report['shards']
            if [shard['index'] for shard in shards] != list(range(policy['shard_count'])):
                raise ValueError(target + ': missing, duplicated, or reordered shard')
            for shard, planned in zip(shards, resolved['shards']):
                if shard['timeout_seconds'] != policy['timeout_seconds'] or shard['expected'] != planned['cases']:
                    raise ValueError(target + ': shard budget or membership changed')
                if 'started_monotonic_ns' in shard:
                    interval = (shard['deadline_monotonic_ns'] - shard['started_monotonic_ns']) / 1e9
                else:
                    interval = shard['deadline_monotonic'] - shard['started_monotonic']
                if abs(interval - policy['timeout_seconds']) > 1e-6:
                    raise ValueError(target + ': actual shard deadline differs from upstream budget')
                if shard['rc'] == 0:
                    ended = shard['completed']
                    if (sorted(ended) != sorted(planned['cases']) or len(set(ended)) != len(ended)
                            or shard['failed'] or shard['errors'] or shard['elapsed_seconds'] > interval):
                        raise ValueError(target + ': passing shard lacks complete, in-budget coverage')
                    if not policy['one_sandbox']:
                        identities = [run['container_id'] for run in shard['runs']]
                        if len(identities) != len(planned['cases']) or len(set(identities)) != len(identities):
                            raise ValueError(target + ': isolated bodies reused a Kernel')
                    elif planned['cases']:
                        if len(shard['runs']) != 1 or shard['runs'][0]['cases'] != planned['cases']:
                            raise ValueError(target + ': one-sandbox shard was split across invocations')
            if report['rc'] == 0 and (any(shard['rc'] for shard in shards) or report['failed']):
                raise ValueError(target + ': passing target hides a failed shard or GTest body')
        return frozen

    @staticmethod
    def enabled(name):
        return not any(part.startswith('DISABLED_') for part in re.split(r'[./]', name))

    @staticmethod
    def matches(name, selected):
        if not selected:
            return True
        positive, _, negative = selected.partition('-')

        def match(pattern):
            expression = re.escape(pattern).replace(r'\*', '.*').replace(r'\?', '.')
            return re.fullmatch(expression, name) is not None

        return any(match(p) for p in (positive or '*').split(':')) and not any(
            match(p) for p in negative.split(':') if p)

    @classmethod
    def plan(cls, target, policy, cases, selected=None):
        # TestIndicesForShard assigns the original discovery indices round-robin.
        # Disabled bodies still occupy indices, even though GTest won't run them.
        shards = []
        for index in range(policy['shard_count']):
            names = cases[index::policy['shard_count']]
            active = [name for name in names if cls.enabled(name) and cls.matches(name, selected)]
            shards.append({'index': index, 'selected': names, 'cases': active})
        return {'target': target, 'policy': policy, 'discovered': cases, 'shards': shards,
                'gtest_filter': selected,
                'discovery_sha256': hashlib.sha256(json.dumps(cases).encode()).hexdigest()}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--verify-bazel', type=Path)
    parser.add_argument('--verify-binaries', type=Path)
    parser.add_argument('--output', type=Path)
    arguments = parser.parse_args()
    resolved = UpstreamPolicy(Path(__file__).resolve().parents[2] / 'third_party/gvisor')
    if arguments.verify_bazel:
        print(f'Bazel policy verified: {resolved.verify_bazel(arguments.verify_bazel, arguments.verify_binaries)} targets; '
              f'{len(resolved.binaries)} original binaries')
    if arguments.output:
        arguments.output.write_text(json.dumps(resolved.freeze(), indent=2) + '\n')
