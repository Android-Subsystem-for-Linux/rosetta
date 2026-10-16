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

# Upstream NewSpecWithArgs uses specutils.AllCapabilities for virtual guest root.
CAPABILITIES = ['CAP_AUDIT_CONTROL', 'CAP_AUDIT_READ', 'CAP_AUDIT_WRITE', 'CAP_BLOCK_SUSPEND', 'CAP_BPF', 'CAP_CHECKPOINT_RESTORE', 'CAP_CHOWN', 'CAP_DAC_OVERRIDE', 'CAP_DAC_READ_SEARCH', 'CAP_FOWNER', 'CAP_FSETID', 'CAP_IPC_LOCK', 'CAP_IPC_OWNER', 'CAP_KILL', 'CAP_LEASE', 'CAP_LINUX_IMMUTABLE', 'CAP_MAC_ADMIN', 'CAP_MAC_OVERRIDE', 'CAP_MKNOD', 'CAP_NET_ADMIN', 'CAP_NET_BIND_SERVICE', 'CAP_NET_BROADCAST', 'CAP_NET_RAW', 'CAP_PERFMON', 'CAP_SETFCAP', 'CAP_SETGID', 'CAP_SETPCAP', 'CAP_SETUID', 'CAP_SYSLOG', 'CAP_SYS_ADMIN', 'CAP_SYS_BOOT', 'CAP_SYS_CHROOT', 'CAP_SYS_MODULE', 'CAP_SYS_NICE', 'CAP_SYS_PACCT', 'CAP_SYS_PTRACE', 'CAP_SYS_RAWIO', 'CAP_SYS_RESOURCE', 'CAP_SYS_TIME', 'CAP_SYS_TTY_CONFIG', 'CAP_WAKE_ALARM']
EXTERNAL = {'host_pty_test', 'connect_external_test', 'bind_external_test', 'pipe_external_test'}
ISOLATED = {'cgroup_test', 'socket_inet_loopback_isolated_test'}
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


def parse_cases(text):
    cases, suite = [], ''
    for raw in text.splitlines():
        line = raw.split('#', 1)[0].rstrip()
        if not line:
            continue
        if not line.startswith(' ') and line.endswith('.'):
            suite = line[:-1]
        elif line.startswith('  ') and suite:
            name = line.strip()
            if not any(part.startswith('DISABLED_') for part in (suite + '/' + name).split('/')):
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
        self.timeout = int(os.environ.get('TEST_TIMEOUT', '600'))
        self.jobs = int(os.environ.get('JOBS', '2'))
        if self.jobs not in (1, 2) or self.timeout != 600:
            raise ValueError('acceptance requires TEST_TIMEOUT=600 and JOBS=1 or 2')
        self.filter = os.environ.get('GTEST_FILTER')
        self.kind = os.environ.get('TEST_KIND', 'upstream')
        if self.kind not in ('upstream', 'probe') or (self.kind == 'probe' and self.binaries == self.build / 'bin'):
            raise ValueError('standalone probes require TEST_KIND=probe and a separate TEST_BIN_DIR')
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
        record = {'device': self.device, 'arch': self.arch, 'timeout_seconds': self.timeout,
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
        if (EXTERNAL | ISOLATED).intersection(self.targets):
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
                raise subprocess.TimeoutExpired('target deadline', 0)
            command = [str(self.repo / 'tests/build/runsc'), '-platform', 'rosetta',
                       '-network', 'none', 'run', '--bundle', str(bundle), identifier]
            with log.open('wb') as stream, (directory / 'stderr.log').open('wb') as errors:
                rc = self.execute_cli(command, stream, errors,
                                      max(0.001, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            rc, error = 124, 'whole-target deadline exceeded'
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
        result = {'label': label, 'rc': rc, 'error': error, 'command': command,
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

    def run_target(self, target):
        started = time.monotonic()
        deadline = started + self.timeout
        if self.kind == 'probe':
            result, _ = self.run_cli(target, 'probe', [], deadline)
            return self.record(target, {'target': target, 'kind': 'standalone-probe', 'rc': result['rc'],
                                        'elapsed_seconds': time.monotonic() - started, 'runs': [result]})
        expected, completed, failed, runs, errors = [], [], [], [], []
        rc = 0
        try:
            arguments = ['--gtest_list_tests']
            if self.filter:
                arguments.append('--gtest_filter=' + self.filter)
            listing, text = self.run_cli(target, 'list', arguments, deadline)
            if listing['rc'] != 0:
                raise RuntimeError('enumeration failed: ' + json.dumps(listing))
            expected = parse_cases(text)
            if not expected:
                if self.filter or 'This test program does NOT link in any test case.' not in text:
                    raise RuntimeError('no matching GTest cases; cannot report PASS')
                result, text = self.run_cli(target, 'case-0', [], deadline)
                if '[==========] Running 0 tests from 0 test suites.' not in text:
                    result['rc'] = result['rc'] or 1
                return self.record(target, {'target': target, 'rc': result['rc'],
                    'elapsed_seconds': time.monotonic() - started, 'expected': [], 'completed': [],
                    'missing': [], 'unexpected': [], 'duplicates': [], 'runs': [result],
                    'empty_compiled_target': True,
                    'coverage_note': 'Original ELF explicitly links no GTest cases; original entry executed, not evidence of architecture capability.'})
            if target == 'socket_stress_test':
                # Fixed upstream TestIndicesForShard: index = block*8 + shard.
                groups = [expected[index::8] for index in range(8)]
            else:
                groups = [expected]
            def group(index, cases):
                if time.monotonic() >= deadline:
                    return {'label': f'case-{index}', 'rc': 124, 'completed': [], 'failed': [], 'error': 'not started before deadline'}
                if target == 'socket_stress_test':
                    arguments = ['--gtest_filter=' + ':'.join(cases)]
                else:
                    arguments = ['--gtest_filter=' + self.filter] if self.filter else []
                result, _ = self.run_cli(target, f'case-{index}', arguments, deadline)
                return result
            with concurrent.futures.ThreadPoolExecutor(max_workers=self.jobs if len(groups) > 1 else 1) as pool:
                futures = [pool.submit(group, index, cases) for index, cases in enumerate(groups) if cases]
                for future in futures:
                    result = future.result()
                    runs.append(result)
                    completed.extend(result['completed'])
                    failed.extend(result['failed'])
                    if result['rc'] or result['failed']:
                        rc = 124 if result['rc'] in (124, 137) else 1
            if time.monotonic() > deadline:
                rc = 124
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as failure:
            errors.append(str(failure))
            rc = 124 if time.monotonic() >= deadline else 1
        missing = sorted(set(expected) - set(completed))
        unexpected = sorted(set(completed) - set(expected))
        duplicates = sorted(name for name in set(completed) if completed.count(name) > 1)
        if missing or unexpected or duplicates:
            rc = rc or 1
        report = {'target': target, 'rc': rc, 'elapsed_seconds': time.monotonic() - started,
                  'expected': expected, 'completed': completed, 'failed': failed, 'missing': missing,
                  'unexpected': unexpected, 'duplicates': duplicates, 'runs': runs, 'errors': errors}
        with (self.output / 'logs' / (target + '.log')).open('w') as aggregate:
            for result in runs:
                path = self.output / 'logs' / target / result['label'] / 'output.log'
                if path.exists():
                    aggregate.write(path.read_text(errors='replace'))
                errors = path.with_name('stderr.log')
                if errors.exists():
                    aggregate.write(errors.read_text(errors='replace'))
        return self.record(target, report)

    def fixtures(self, targets):
        # One instrumentation for the entire phase; AMS must not kill concurrent CLI guests.
        self.shell('run-as', 'com.github.rosetta.app', 'mkdir', '-p', 'files/upstream-inputs')
        for target in targets:
            config = self.output / ('fixture-' + target + '.json')
            config.write_text(json.dumps(self.base_spec(target), indent=2) + '\n')
            remote = self.remote + '/' + config.name
            self.adb('push', str(config), remote)
            self.shell('run-as', 'com.github.rosetta.app', 'cp', remote, 'files/upstream-inputs/' + target + '.json')
            self.shell('rm', remote)
        self.shell('run-as', 'com.github.rosetta.app', 'rm', '-rf', 'files/upstream-fixtures')
        classes = []
        external = [target for target in targets if target in EXTERNAL]
        isolated = [target for target in targets if target in ISOLATED]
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
            log = self.shell(*arguments, timeout=self.timeout * len(targets) + 120, check=False)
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
                if target in ISOLATED:
                    identities = [run.get('container_id') for run in report.get('runs', [])]
                    independent = len(identities) == len(report['expected']) and None not in identities and len(set(identities)) == len(identities)
                    bounded = report.get('jobs') == self.jobs and 0 < report.get('peak_active_kernels', 0) <= self.jobs
                    if not independent or not bounded:
                        report['rc'] = report['rc'] or 1
                        report.setdefault('errors', []).append('independent Kernel or Jobs limit evidence missing')
            else:
                report = {'target': target, 'rc': 1, 'error': failure or 'missing instrumentation target result', 'expected': [], 'completed': []}
            with (self.output / 'logs' / (target + '.log')).open('w') as aggregate:
                for log in sorted((self.output / 'logs' / target).glob('case-*/*.log')):
                    aggregate.write(log.read_text(errors='replace'))
            reports.append(self.record(target, report))
        return reports

    def run(self):
        frozen = self.freeze()
        self.stage()
        external = [target for target in self.targets if target in (EXTERNAL | ISOLATED)] if self.kind == 'upstream' else []
        reports = self.fixtures(external) if external else []
        if external:
            # Instrumentation stops the target package on exit. Some ROMs then
            # reject the CLI's background FGS doorbell until the app is opened.
            self.shell('am', 'start', '-W', '-n',
                       'com.github.rosetta.app/com.github.rosetta.app.MainActivity')
        ordinary = []
        def flush():
            with concurrent.futures.ThreadPoolExecutor(max_workers=self.jobs) as pool:
                reports.extend(pool.map(self.run_target, ordinary))
            ordinary.clear()
        for target in self.targets:
            if target in external:
                continue
            if target == 'socket_stress_test':
                flush()
                reports.append(self.run_target(target))
            else:
                ordinary.append(target)
        flush()
        if self.installed_hash('com.github.rosetta.app') != frozen['apk']:
            raise RuntimeError('installed APK changed during validation')
        if (EXTERNAL | ISOLATED).intersection(self.targets) and self.installed_hash('com.github.rosetta.app.test') != frozen['test_apk']:
            raise RuntimeError('installed test APK changed during validation')
        for target in self.targets:
            if digest(self.binaries / target) != frozen['elf'][target]:
                raise RuntimeError('original ELF changed during validation: ' + target)
        summary = {'total': len(reports), 'pass': sum(report['rc'] == 0 for report in reports),
                   'failed': sorted(report['target'] for report in reports if report['rc']),
                   'apk': frozen['apk'], 'runsc': frozen['runsc'], 'targets': reports}
        (self.output / 'summary.json').write_text(json.dumps(summary, indent=2) + '\n')
        print(f'{self.arch} 4 KiB: pass={summary["pass"]} fail={len(summary["failed"])} total={summary["total"]}')
        return bool(summary['failed'])


if __name__ == '__main__':
    if sys.argv[1] == '--run':
        sys.exit(Runner(Path(__file__).resolve().parents[2], sys.argv[2:]).run())
    configure_case(sys.argv[1], Path(sys.argv[2]))
