"""Fixed upstream OCI prerequisites and Android test orchestration."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tarfile
import time

from policy import UpstreamPolicy

# Upstream NewSpecWithArgs uses specutils.AllCapabilities for virtual guest root.
CAPABILITIES = ['CAP_AUDIT_CONTROL', 'CAP_AUDIT_READ', 'CAP_AUDIT_WRITE', 'CAP_BLOCK_SUSPEND', 'CAP_BPF', 'CAP_CHECKPOINT_RESTORE', 'CAP_CHOWN', 'CAP_DAC_OVERRIDE', 'CAP_DAC_READ_SEARCH', 'CAP_FOWNER', 'CAP_FSETID', 'CAP_IPC_LOCK', 'CAP_IPC_OWNER', 'CAP_KILL', 'CAP_LEASE', 'CAP_LINUX_IMMUTABLE', 'CAP_MAC_ADMIN', 'CAP_MAC_OVERRIDE', 'CAP_MKNOD', 'CAP_NET_ADMIN', 'CAP_NET_BIND_SERVICE', 'CAP_NET_BROADCAST', 'CAP_NET_RAW', 'CAP_PERFMON', 'CAP_SETFCAP', 'CAP_SETGID', 'CAP_SETPCAP', 'CAP_SETUID', 'CAP_SYSLOG', 'CAP_SYS_ADMIN', 'CAP_SYS_BOOT', 'CAP_SYS_CHROOT', 'CAP_SYS_MODULE', 'CAP_SYS_NICE', 'CAP_SYS_PACCT', 'CAP_SYS_PTRACE', 'CAP_SYS_RAWIO', 'CAP_SYS_RESOURCE', 'CAP_SYS_TIME', 'CAP_SYS_TTY_CONFIG', 'CAP_WAKE_ALARM']
EXTERNAL = {'host_pty_test', 'connect_external_test', 'bind_external_test', 'pipe_external_test'}
EXTRA_NICS = {'socket_bind_to_device_test', 'socket_bind_to_device_sequence_test', 'socket_bind_to_device_distribution_test'}
COMPLETED = re.compile(r'\[\s*(OK|FAILED|SKIPPED)\s*\] ([^ ,]+)(?:, where[^\n]*)? \(\d+ ms\)', re.MULTILINE)
STARTED = re.compile(r'\[ RUN\s*\] ([^\s]+)')


def configure_spec(target, spec):
    spec['process']['capabilities'] = {
        field: CAPABILITIES for field in
        ('bounding', 'effective', 'inheritable', 'permitted', 'ambient')
    }
    annotations = spec.setdefault('annotations', {})
    annotations['dev.gvisor.flag.allow-suid'] = 'true'
    annotations['dev.gvisor.flag.allow-packet-socket-write'] = 'true'
    if target in EXTRA_NICS:
        annotations['dev.rosetta.network.extra-nics'] = '5'
    if target in {'cgroup_test', 'cgroup2_test'}:
        spec['mounts'].append({'destination': '/sys/fs/cgroup', 'type': 'cgroup' if target == 'cgroup_test' else 'cgroup2'})
    return spec


def configure_case(target, path):
    path.write_text(json.dumps(configure_spec(target, json.loads(path.read_text())), indent=2) + '\n')


def parse_cases(text, include_disabled=False):
    cases, suite = [], ''
    for raw in text.splitlines():
        line = raw.split('#', 1)[0].rstrip()
        if not line:
            continue
        if not line.startswith(' ') and line.endswith('.'):
            suite = line[:-1]
        elif line.startswith('  ') and suite:
            name = line.strip()
            if include_disabled or UpstreamPolicy.enabled(suite + '.' + name):
                cases.append(suite + '.' + name)
    return cases


def digest(path):
    value = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


class Runner:
    TERMINATE_GRACE_SECONDS = 6

    @staticmethod
    def gtest_result(rc, text):
        started = STARTED.findall(text)
        terminal = COMPLETED.findall(text)
        completed = [name for status, name in terminal]
        failed = [name for status, name in terminal if status == 'FAILED']
        exit_completed = []
        # Some original tests intentionally exit successfully in the last body.
        # An explicit assertion or failed terminal marker never counts as that exit.
        if (rc == 0 and started and started[-1] not in completed
                and set(started[:-1]).issubset(completed)
                and not re.search(r':\d+: Failure\b|\[\s*FAILED\s*\]', text)):
            completed.append(started[-1])
            exit_completed.append(started[-1])
        return {'started': started, 'completed': completed, 'failed': failed,
                'exit_completed': exit_completed}

    def __init__(self, repo, targets):
        self.repo = repo
        self.targets = targets
        self.device = os.environ.get('RUNSC_DEVICE', 'emulator-5554')
        self.arch = os.environ.get('TEST_ARCH', 'arm64')
        self.build = repo / 'tests/build/upstream' / self.arch
        self.binaries = Path(os.environ.get('TEST_BIN_DIR', self.build / 'bin'))
        self.output = Path(os.environ.get('TEST_RESULT_DIR', self.build))
        self.private = f'files/upstream-rootfs-{self.arch}'
        self.root = '/data/user/0/com.github.rosetta.app/' + self.private
        self.remote = f'/data/local/tmp/rosetta-upstream/{self.arch}'
        self.runid = str(time.time_ns())
        self.jobs = int(os.environ.get('JOBS', '2'))
        if self.jobs not in (1, 2):
            raise ValueError('JOBS must be 1 or 2')
        if 'TEST_TIMEOUT' in os.environ:
            raise ValueError('TEST_TIMEOUT cannot override the fixed upstream execution policy')
        self.filter = os.environ.get('GTEST_FILTER')
        self.kind = os.environ.get('TEST_KIND', 'upstream')
        if self.kind not in ('upstream', 'probe') or (self.kind == 'probe' and self.binaries == self.build / 'bin'):
            raise ValueError('standalone probes require TEST_KIND=probe and a separate TEST_BIN_DIR')
        self.upstream = UpstreamPolicy(repo / 'third_party/gvisor')
        self.policies = {}
        for target in targets:
            if self.kind == 'probe':
                seconds = int(os.environ.get('PROBE_TIMEOUT', '300'))
                policy = {'timeout_seconds': seconds, 'shard_count': 1, 'one_sandbox': True,
                          'budget_source': 'standalone-probe'}
            elif target in self.upstream.targets:
                policy = self.upstream.targets[target]
            else:
                # A cc_binary without syscall_test has no upstream timeout to reproduce.
                # It retains full coverage in a separately identified diagnostic scope.
                seconds = int(os.environ.get('SUPPLEMENTAL_TIMEOUT', '0'))
                if seconds <= 0:
                    raise ValueError(target + ': no upstream syscall_test declaration; '
                                     'SUPPLEMENTAL_TIMEOUT is required for supplemental diagnostics')
                policy = {'timeout_seconds': seconds, 'shard_count': 1, 'one_sandbox': True,
                          'budget_source': 'supplemental-explicit', 'label': None,
                          'declaration': None, 'size': None, 'timeout': None}
            if policy['timeout_seconds'] <= 0:
                raise ValueError('execution budget must be positive')
            self.policies[target] = policy
        self.isolated = {name for name, policy in self.policies.items() if not policy['one_sandbox']}
        for directory in ('logs', 'results', 'bundles'):
            (self.output / directory).mkdir(parents=True, exist_ok=True)

    def adb(self, *arguments, timeout=60, check=True):
        return subprocess.run(['adb', '-s', self.device, *arguments], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, timeout=timeout, check=check).stdout

    def shell(self, *arguments, timeout=60, check=True):
        return self.adb('shell', shlex.join(str(arg) for arg in arguments), timeout=timeout, check=check)

    def base_spec(self, target, extra_args=()):
        support = ('32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,'
                   + ('INT3:TRUE,VSYSCALL:TRUE' if self.arch == 'x86_64'
                      else 'INT3:FALSE,VSYSCALL:FALSE'))
        environment = ['TEST_ON_GVISOR=systrap', 'GVISOR_NETWORK=none', 'GVISOR_RUNTIME=runsc',
                       'IOURING_ENABLED=FALSE', 'GVISOR_SAVE_TEST=FALSE', 'TEST_TMPDIR=/tmp',
                       'RUNFILES_DIR=/', 'TEST_SRCDIR=/', 'TEST_WORKSPACE=_main',
                       'GVISOR_PLATFORM_SUPPORT=' + support]
        for variable in ('BOX64_DYNAREC', 'BOX64_DYNACACHE', 'BOX64_LOG', 'BOX64_DYNAREC_LOG'):
            if 'TEST_' + variable in os.environ:
                environment.append(variable + '=' + os.environ['TEST_' + variable])
        return configure_spec(target, {
            'ociVersion': '1.0.2',
            'process': {'args': ['/bin/' + target, *extra_args], 'env': environment, 'cwd': '/'},
            'root': {'path': self.root}, 'hostname': 'rosetta',
            'mounts': [{'destination': destination, 'type': kind} for destination, kind in (
                ('/proc', 'proc'), ('/sys', 'sysfs'), ('/tmp', 'tmpfs'), ('/dev', 'devtmpfs'),
                ('/dev/pts', 'devpts'), ('/dev/shm', 'tmpfs'), ('/dev/mqueue', 'mqueue'))],
        })

    def installed_hash(self, package):
        paths = self.shell('pm', 'path', package).decode().splitlines()
        if len(paths) != 1 or not paths[0].startswith('package:'):
            raise RuntimeError('one installed APK required: ' + package)
        return self.shell('sha256sum', paths[0].removeprefix('package:').strip()).decode().split()[0]

    def dexopt_status(self, package):
        """ART 编译状态影响每个 Worker 进程的出生耗时,随成绩一起冻结。"""
        lines = self.shell('dumpsys', 'package', 'dexopt').decode().splitlines()
        for index, line in enumerate(lines):
            if line.strip() == '[' + package + ']':
                for status in lines[index + 1:index + 4]:
                    match = re.search(r'status=([^\]]+)\]', status)
                    if match:
                        return match.group(1)
        return 'unknown'

    def freeze(self):
        if (self.output / 'freeze.json').exists():
            raise ValueError('use a fresh TEST_RESULT_DIR; frozen runs cannot be overwritten')
        online = self.shell('cat', '/sys/devices/system/cpu/online').decode().strip()
        cpus = 0
        for span in online.split(','):
            bounds = [int(value) for value in span.split('-')]
            cpus += bounds[-1] - bounds[0] + 1
        smaps = self.shell('cat', '/proc/self/smaps').decode()
        page = re.search(r'^KernelPageSize:\s+(\d+) kB$', smaps, re.MULTILINE)
        if page is None or int(page.group(1)) != 4:
            raise ValueError('acceptance requires an actual 4 KiB page device')
        record = {'device': self.device, 'arch': self.arch,
                  'execution_policy': self.upstream.freeze(), 'target_policy': self.policies,
                  'jobs': self.jobs, 'gtest_filter': self.filter, 'targets': self.targets, 'kind': self.kind,
                  'apk': self.installed_hash('com.github.rosetta.app'),
                  'dexopt': self.dexopt_status('com.github.rosetta.app'),
                  'runsc': digest(self.repo / 'tests/build/runsc'),
                  'elf': {target: digest(self.binaries / target) for target in self.targets},
                  'rootfs_inputs': {str(path.relative_to(self.repo)): digest(path)
                                    for directory in (self.build / 'lib', self.build / 'aux')
                                    for path in sorted(directory.rglob('*')) if path.is_file()},
                  'api': self.shell('getprop', 'ro.build.version.sdk').decode().strip(),
                  'kernel': self.shell('uname', '-a').decode().strip(),
                  'cpus': cpus, 'cpu_online': online, 'page_size': 4096,
                  'source': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=self.repo).decode().strip(),
                  'source_diff': hashlib.sha256(subprocess.check_output(['git', 'diff', '--submodule=diff'], cwd=self.repo)).hexdigest()}
        if (EXTERNAL | self.isolated).intersection(self.targets):
            record['test_apk'] = self.installed_hash('com.github.rosetta.app.test')
        (self.output / 'freeze.json').write_text(json.dumps(record, indent=2) + '\n')
        return record

    def stage(self):
        # Common test-bed setup precedes target timers. These are original test
        # ELFs, not product x64loader resources; prepare_rootfs supplies the auxiliaries.
        for target in self.targets:
            source = self.binaries / target
            destination = self.remote + '/rootfs/bin/' + target
            self.adb('push', str(source), destination, timeout=120)
            self.shell('run-as', 'com.github.rosetta.app', 'cp', destination, self.private + '/bin/' + target)
            self.shell('run-as', 'com.github.rosetta.app', 'chmod', '755', self.private + '/bin/' + target)
            copied = self.shell('run-as', 'com.github.rosetta.app', 'sha256sum', self.private + '/bin/' + target).decode().split()[0]
            if copied != digest(source):
                raise RuntimeError('guest ELF copy is incomplete: ' + target)
            # The guest reads only the verified App-private copy. Do not retain
            # a second full suite in shell staging on small emulator disks.
            self.shell('rm', destination)
        hashes = self.shell('run-as', 'com.github.rosetta.app', 'sha256sum',
                            *(self.private + '/bin/' + target for target in self.targets)).decode().splitlines()
        staged = {Path(line.split()[1]).name: line.split()[0] for line in hashes}
        if staged != {target: digest(self.binaries / target) for target in self.targets}:
            raise RuntimeError('staged guest ELF fingerprints differ from original inputs')
        (self.output / 'staged-elf.json').write_text(json.dumps(staged, indent=2) + '\n')

    def execute_cli(self, command, stdout, stderr, timeout):
        with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                              env={**os.environ, 'ANDROID_SERIAL': self.device}) as process:
            try:
                return process.wait(timeout=timeout)
            finally:
                if process.poll() is None:
                    # Preserve the timeout; SIGTERM only gives the CLI its own reverse/stdio cleanup.
                    process.terminate()
                    try:
                        process.wait(timeout=self.TERMINATE_GRACE_SECONDS)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()

    def run_cli(self, target, label, arguments, deadline):
        directory = self.output / 'logs' / target / label
        directory.mkdir(parents=True, exist_ok=True)
        identifier = f'baseline-{target.replace("_", "-")}-{self.runid}-{label}'
        bundle = self.output / 'bundles' / identifier
        bundle.mkdir()
        config = bundle / 'config.json'
        config.write_text(json.dumps(self.base_spec(target, arguments), indent=2) + '\n')
        rc, error = 1, None
        log = directory / 'output.log'
        command = None
        try:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired('shard deadline', 0)
            command = [str(self.repo / 'tests/build/runsc'), '-platform', 'rosetta',
                       '-network', 'none', 'run', '--bundle', str(bundle), identifier]
            with log.open('wb') as stream, (directory / 'stderr.log').open('wb') as errors:
                rc = self.execute_cli(command, stream, errors,
                                      max(0.001, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            rc, error = 124, 'upstream shard deadline exceeded'
        except (OSError, subprocess.CalledProcessError) as failure:
            error = str(failure)
        finally:
            if rc != 0:
                with (directory / 'cleanup.log').open('wb') as stream:
                    for operation in (['kill', '--all', identifier, '9'], ['delete', identifier]):
                        try:
                            self.execute_cli([str(self.repo / 'tests/build/runsc'),
                                              '-platform', 'rosetta', *operation],
                                             stream, subprocess.STDOUT, 20)
                        except subprocess.TimeoutExpired as failure:
                            stream.write(str(failure).encode())
        text = log.read_text(errors='replace') if log.exists() else ''
        result = {'label': label, 'rc': rc, 'error': error, 'command': command, 'container_id': identifier,
                  'config': str(config.relative_to(self.output)), 'config_sha256': digest(config),
                  **self.gtest_result(rc, text)}
        (directory / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
        return result, text

    def record(self, target, report):
        (self.output / 'logs' / target).mkdir(parents=True, exist_ok=True)
        (self.output / 'logs' / target / 'result.json').write_text(json.dumps(report, indent=2) + '\n')
        passed = report['rc'] == 0
        line = f'{"PASS" if passed else "FAIL"} {target}' + ('' if passed else f' rc={report["rc"]}')
        (self.output / 'results' / target).write_text(line + '\n')
        print(f'{line} ({report.get("elapsed_seconds", 0):.2f}s)', flush=True)
        return report

    def prepare_target(self, target):
        policy = self.policies[target]
        if self.kind == 'probe':
            return {'target': target, 'policy': policy, 'shards': [{'index': 0, 'cases': []}]}
        # Discovery freezes membership before scheduling. Each actual shard repeats
        # discovery under its own upstream budget, like the upstream Go runner.
        listing, text = self.run_cli(target, 'discovery', ['--gtest_list_tests'],
                                     time.monotonic() + policy['timeout_seconds'])
        if listing['rc'] != 0:
            raise RuntimeError('enumeration failed: ' + json.dumps(listing))
        cases = parse_cases(text, include_disabled=True)
        empty = not cases and 'This test program does NOT link in any test case.' in text
        plan = UpstreamPolicy.plan(target, policy, cases, self.filter)
        if not any(shard['cases'] for shard in plan['shards']) and not empty:
            raise RuntimeError('no matching GTest cases; cannot report PASS: ' + target)
        plan['empty_compiled_target'] = empty
        path = self.output / 'logs' / target / 'plan.json'
        path.write_text(json.dumps(plan, indent=2) + '\n')
        return plan

    def run_shard(self, plan, shard):
        started = time.monotonic()
        seconds = plan['policy']['timeout_seconds']
        deadline = started + seconds
        target, index = plan['target'], shard['index']
        prefix = f'shard-{index}'
        runs, errors, completed, failed = [], [], [], []
        rc = 0
        try:
            if self.kind != 'probe':
                listing, text = self.run_cli(target, prefix + '-list', ['--gtest_list_tests'], deadline)
                if listing['rc'] != 0 or parse_cases(text, include_disabled=True) != plan['discovered']:
                    raise RuntimeError('shard discovery failed or changed: ' + json.dumps(listing))
            if self.kind == 'probe' or plan.get('empty_compiled_target'):
                groups = [[]]
            elif plan['policy']['one_sandbox']:
                groups = [shard['cases']] if shard['cases'] else []
            else:
                groups = [[name] for name in shard['cases']]
            # The upstream Go runner does not call t.Parallel for isolated bodies.
            # Every body in this shard shares the same deadline, including setup.
            for position, cases in enumerate(groups):
                label = prefix + f'-case-{position}'
                arguments = ['--gtest_filter=' + ':'.join(cases)] if cases else []
                result, text = self.run_cli(target, label, arguments, deadline)
                result['cases'] = cases
                if plan.get('empty_compiled_target') and '[==========] Running 0 tests from 0 test suites.' not in text:
                    result['rc'] = result['rc'] or 1
                runs.append(result)
                completed.extend(result['completed'])
                failed.extend(result['failed'])
                if result['rc'] or result['failed']:
                    rc = 124 if result['rc'] == 124 or rc == 124 else 1
                if time.monotonic() >= deadline:
                    rc = 124
                    break
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as failure:
            errors.append(str(failure))
            rc = 124 if time.monotonic() >= deadline else 1
        missing = sorted(set(shard['cases']) - set(completed))
        unexpected = sorted(set(completed) - set(shard['cases']))
        duplicates = sorted(name for name in set(completed) if completed.count(name) > 1)
        if missing or unexpected or duplicates:
            rc = rc or 1
        report = {'index': index, 'rc': rc, 'timeout_seconds': seconds,
                  'started_monotonic': started, 'deadline_monotonic': deadline,
                  'elapsed_seconds': time.monotonic() - started,
                  'expected': shard['cases'], 'completed': completed, 'failed': failed,
                  'missing': missing, 'unexpected': unexpected, 'duplicates': duplicates,
                  'runs': runs, 'errors': errors}
        (self.output / 'logs' / target / (prefix + '.json')).write_text(json.dumps(report, indent=2) + '\n')
        return report

    def run_targets(self, plans):
        work = [(plan, shard) for plan in plans for shard in plan['shards']]
        with concurrent.futures.ThreadPoolExecutor(max_workers=self.jobs) as pool:
            results = list(pool.map(lambda item: self.run_shard(*item), work))
        reports, offset = [], 0
        for plan in plans:
            shards = results[offset:offset + len(plan['shards'])]
            offset += len(shards)
            reports.append(self.finish_target(plan, shards))
        return reports

    def run_target(self, target):
        return self.run_targets([self.prepare_target(target)])[0]

    def finish_target(self, plan, shards):
        target = plan['target']
        expected = [name for shard in plan['shards'] for name in shard['cases']]
        completed = [name for shard in shards for name in shard['completed']]
        failed = [name for shard in shards for name in shard['failed']]
        runs = [run for shard in shards for run in shard['runs']]
        rc = 124 if any(shard['rc'] == 124 for shard in shards) else int(any(shard['rc'] for shard in shards))
        report = {'target': target, 'rc': rc, 'policy': plan['policy'], 'shards': shards,
                  'elapsed_seconds': max(shard['started_monotonic'] + shard['elapsed_seconds'] for shard in shards)
                                     - min(shard['started_monotonic'] for shard in shards),
                  'expected': expected, 'completed': completed, 'failed': failed,
                  'missing': sorted(set(expected) - set(completed)),
                  'unexpected': sorted(set(completed) - set(expected)),
                  'duplicates': sorted(name for name in set(completed) if completed.count(name) > 1),
                  'runs': runs, 'empty_compiled_target': plan.get('empty_compiled_target', False)}
        if report['missing'] or report['unexpected'] or report['duplicates']:
            report['rc'] = report['rc'] or 1
        with (self.output / 'logs' / (target + '.log')).open('w') as aggregate:
            for log in sorted((self.output / 'logs' / target).rglob('*.log')):
                aggregate.write(log.read_text(errors='replace'))
        return self.record(target, report)

    def fixtures(self, targets, plans):
        # One instrumentation for the entire phase; AMS must not kill concurrent CLI guests.
        self.shell('run-as', 'com.github.rosetta.app', 'mkdir', '-p', 'files/upstream-inputs')
        for target in targets:
            config = self.output / ('fixture-' + target + '.json')
            config.write_text(json.dumps({'spec': self.base_spec(target), 'execution': plans[target]}, indent=2) + '\n')
            remote = self.remote + '/' + config.name
            self.adb('push', str(config), remote)
            self.shell('run-as', 'com.github.rosetta.app', 'cp', remote, 'files/upstream-inputs/' + target + '.json')
            self.shell('rm', remote)
        self.shell('run-as', 'com.github.rosetta.app', 'rm', '-rf', 'files/upstream-fixtures')
        classes = []
        external = [target for target in targets if target in EXTERNAL]
        isolated = [target for target in targets if target in self.isolated and target not in EXTERNAL]
        if external:
            classes.append('com.github.rosetta.app.UpstreamHostFixtureTest#externalFixtures')
        if isolated:
            classes.append('com.github.rosetta.app.UpstreamKernelIsolationTest#isolatedTargets')
        arguments = ['am', 'instrument', '-w', '-r', '-e', 'class', ','.join(classes), '-e', 'jobs', str(self.jobs)]
        if external:
            arguments += ['-e', 'targets', ','.join(external)]
        if isolated:
            arguments += ['-e', 'isolatedTargets', ','.join(isolated)]
        if self.filter:
            arguments += ['-e', 'gtestFilter', self.filter]
        arguments += ['com.github.rosetta.app.test/androidx.test.runner.AndroidJUnitRunner']
        failure = None
        try:
            budget = sum(self.policies[target]['timeout_seconds'] * self.policies[target]['shard_count']
                         for target in targets)
            log = self.shell(*arguments, timeout=budget + 120, check=False)
            (self.output / 'fixtures-instrumentation.log').write_bytes(log)
        except subprocess.TimeoutExpired as error:
            failure = str(error)
        archive = self.output / 'fixtures.tar'
        archive.write_bytes(self.adb('exec-out', 'run-as', 'com.github.rosetta.app', 'tar', '-C', 'files', '-cf', '-', 'upstream-fixtures', check=False))
        with tarfile.open(archive) as tar:
            for member in tar.getmembers():
                parts = Path(member.name).parts
                if not member.isfile() or len(parts) < 3 or parts[0] != 'upstream-fixtures' or parts[1] not in targets or '..' in parts:
                    continue
                destination = self.output / 'logs' / Path(*parts[1:])
                destination.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as stream:
                    destination.write_bytes(stream.read())
        reports = []
        for target in targets:
            path = self.output / 'logs' / target / 'result.json'
            if path.exists():
                report = json.loads(path.read_text())
                if not report['expected'] or set(report['expected']) != set(report['completed']):
                    report['rc'] = report['rc'] or 1
                if target in self.isolated:
                    identities = [run.get('container_id') for run in report.get('runs', [])]
                    independent = len(identities) == len(report['expected']) and None not in identities and len(set(identities)) == len(identities)
                    bounded = report.get('jobs') == self.jobs and 0 < report.get('peak_active_kernels', 0) <= self.jobs
                    if not independent or not bounded:
                        report['rc'] = report['rc'] or 1
                        report.setdefault('errors', []).append('independent Kernel or Jobs limit evidence missing')
            else:
                report = {'target': target, 'rc': 1, 'error': failure or 'missing instrumentation target result', 'expected': [], 'completed': []}
            with (self.output / 'logs' / (target + '.log')).open('w') as aggregate:
                for log in sorted((self.output / 'logs' / target).rglob('*.log')):
                    aggregate.write(log.read_text(errors='replace'))
            reports.append(self.record(target, report))
        return reports

    def run(self):
        frozen = self.freeze()
        self.stage()
        with concurrent.futures.ThreadPoolExecutor(max_workers=self.jobs) as pool:
            prepared = list(pool.map(self.prepare_target, self.targets))
        plans = {plan['target']: plan for plan in prepared}
        external = [target for target in self.targets if target in (EXTERNAL | self.isolated)] if self.kind == 'upstream' else []
        reports = self.fixtures(external, plans) if external else []
        if external:
            # Instrumentation stops the target package on exit. Some ROMs then
            # reject the CLI's background FGS doorbell until the app is opened.
            self.shell('am', 'start', '-W', '-n',
                       'com.github.rosetta.app/com.github.rosetta.app.MainActivity')
        reports.extend(self.run_targets([plans[target] for target in self.targets if target not in external]))
        if self.installed_hash('com.github.rosetta.app') != frozen['apk']:
            raise RuntimeError('installed APK changed during validation')
        if (EXTERNAL | self.isolated).intersection(self.targets) and self.installed_hash('com.github.rosetta.app.test') != frozen['test_apk']:
            raise RuntimeError('installed test APK changed during validation')
        for target in self.targets:
            if digest(self.binaries / target) != frozen['elf'][target]:
                raise RuntimeError('original ELF changed during validation: ' + target)
        scopes = {}
        for source in sorted({policy['budget_source'] for policy in self.policies.values()}):
            subset = [report for report in reports if self.policies[report['target']]['budget_source'] == source]
            scopes[source] = {'total': len(subset), 'pass': sum(report['rc'] == 0 for report in subset),
                              'targets': [report['target'] for report in subset]}
        summary = {'total': len(reports), 'pass': sum(report['rc'] == 0 for report in reports),
                   'failed': sorted(report['target'] for report in reports if report['rc']),
                   'apk': frozen['apk'], 'runsc': frozen['runsc'], 'targets': reports, 'scopes': scopes}
        (self.output / 'summary.json').write_text(json.dumps(summary, indent=2) + '\n')
        print(f'{self.arch} 4 KiB: pass={summary["pass"]} fail={len(summary["failed"])} total={summary["total"]}')
        return bool(summary['failed'])


if __name__ == '__main__':
    if sys.argv[1] == '--run':
        sys.exit(Runner(Path(__file__).resolve().parents[2], sys.argv[2:]).run())
    configure_case(sys.argv[1], Path(sys.argv[2]))
