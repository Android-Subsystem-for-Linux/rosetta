"""Orchestrator for running the fixed-release gVisor upstream syscall suite on Android."""

from __future__ import annotations

import glob
import hashlib
import os
import re
import subprocess
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

from ..core.bazel import bazel_build_outputs, first_target_output, target_outputs
from ..core.context import APP_PACKAGE, DeviceContext, check_exit_code, git_head
from ..core.stats import file_digest, parallel_map, write_json
from ..core.workspace import DeviceWorkspace
from ..ops.instrument import TEST_PACKAGE
from .fixtures import EXTERNAL_TARGETS, EXTRA_NIC_TARGETS, run_fixtures
from .policy import TargetPolicy, UpstreamPlan, UpstreamPolicy, load_upstream_policy_file
from .rootfs import stage_upstream_rootfs, upstream_aux_guest_path, upstream_rootfs_guest_path
from .shard import ShardExecutor, TargetReport

ALL_CAPABILITIES: tuple[str, ...] = (
    "CAP_AUDIT_CONTROL",
    "CAP_AUDIT_READ",
    "CAP_AUDIT_WRITE",
    "CAP_BLOCK_SUSPEND",
    "CAP_BPF",
    "CAP_CHECKPOINT_RESTORE",
    "CAP_CHOWN",
    "CAP_DAC_OVERRIDE",
    "CAP_DAC_READ_SEARCH",
    "CAP_FOWNER",
    "CAP_FSETID",
    "CAP_IPC_LOCK",
    "CAP_IPC_OWNER",
    "CAP_KILL",
    "CAP_LEASE",
    "CAP_LINUX_IMMUTABLE",
    "CAP_MAC_ADMIN",
    "CAP_MAC_OVERRIDE",
    "CAP_MKNOD",
    "CAP_NET_ADMIN",
    "CAP_NET_BIND_SERVICE",
    "CAP_NET_BROADCAST",
    "CAP_NET_RAW",
    "CAP_PERFMON",
    "CAP_SETFCAP",
    "CAP_SETGID",
    "CAP_SETPCAP",
    "CAP_SETUID",
    "CAP_SYSLOG",
    "CAP_SYS_ADMIN",
    "CAP_SYS_BOOT",
    "CAP_SYS_CHROOT",
    "CAP_SYS_MODULE",
    "CAP_SYS_NICE",
    "CAP_SYS_PACCT",
    "CAP_SYS_PTRACE",
    "CAP_SYS_RAWIO",
    "CAP_SYS_RESOURCE",
    "CAP_SYS_TIME",
    "CAP_SYS_TTY_CONFIG",
    "CAP_WAKE_ALARM",
)

_PAGE_SIZE_RE = re.compile(r"(?m)^KernelPageSize:\s+(\d+)\s+kB$")
_SUPPORTED_HOST_PAGE_SIZES = (4096, 16384)
_DEXOPT_DUMPSYS_RE = re.compile(
    r"(?m)^[ \t]*path: [^\r\n]+/base\.apk\r?\n[ \t]+arm64: \[status=([^\]]+)\]"
)
_OATDUMP_FILTER_RE = re.compile(r"(?m)^compiler-filter = (\S+)\s*$")


def parse_kernel_page_size(smaps: str) -> int:
    match = _PAGE_SIZE_RE.search(smaps)
    if not match:
        raise RuntimeError("cannot determine device KernelPageSize from /proc/self/smaps")
    page_size = int(match.group(1)) * 1024
    if page_size not in _SUPPORTED_HOST_PAGE_SIZES:
        raise RuntimeError(f"unsupported device host page size: {page_size} bytes")
    return page_size


def _count_online_cpus(online: str) -> int:
    cpus = 0
    for raw_span in online.split(","):
        span = raw_span.strip()
        if not span:
            continue
        if "-" in span:
            low_s, high_s = span.split("-", 1)
            cpus += int(high_s) - int(low_s) + 1
        else:
            cpus += 1
    return cpus


@dataclass
class UpstreamRun:
    ctx: DeviceContext
    arch: str = "arm64"
    jobs: int = 2
    gtest_filter: str = ""
    probe: bool = False
    bin_dir: str = ""
    env: list[str] = field(default_factory=list)
    targets: list[str] = field(default_factory=list)
    bin_files: dict[str, str] = field(default_factory=dict)
    rootfs_files: dict[str, str] = field(default_factory=dict)
    aux_files: dict[str, str] = field(default_factory=dict)
    upstream: UpstreamPolicy | None = None
    policies: dict[str, TargetPolicy] = field(default_factory=dict)
    private_dir: str = ""
    root_dir: str = ""
    cli: str = ""
    run_id: str = ""
    epoch: float = field(default_factory=time.monotonic)

    def target_path(self, target: str) -> str:
        if target in self.bin_files:
            return self.bin_files[target]
        return os.path.join(self.bin_dir, target)

    def fixture_targets(self) -> list[str]:
        if self.probe:
            return []
        return [
            t for t in self.targets if t in EXTERNAL_TARGETS or not self.policies[t].one_sandbox
        ]

    def prepare_inputs(self) -> None:
        self.rootfs_files = {}
        self.aux_files = {}
        policy_target = "//tests/upstream:policy_json"
        if self.bin_dir:
            self.bin_dir = self.ctx.path(self.bin_dir)
        aux_target = f"//tests/upstream:aux_{self.arch}"
        rootfs_target = f"//tests/upstream:rootfs_{self.arch}"
        bins_target = f"//tests/upstream:bins_{self.arch}"
        build_targets = [policy_target]
        if not self.bin_files and self.probe:
            if not self.bin_dir:
                build_targets.append("//tests/upstream:probes")
        elif not self.bin_files:
            build_targets.extend([aux_target, rootfs_target])
            if not self.bin_dir and not self.targets:
                build_targets.append(bins_target)
            elif not self.bin_dir:
                build_targets.extend(
                    f"@gvisor_upstream_tests//:{self.arch}_{name}" for name in self.targets
                )
        by_target, _ = bazel_build_outputs(self.ctx, "", *build_targets)
        policy_path = first_target_output(by_target, policy_target)
        self.upstream = load_upstream_policy_file(policy_path)
        if self.bin_files:
            if not self.targets:
                self.targets = sorted(self.bin_files)
            return
        if not self.probe:
            for p in target_outputs(by_target, rootfs_target):
                self.rootfs_files[upstream_rootfs_guest_path(self.arch, p)] = p
            for p in target_outputs(by_target, aux_target):
                self.aux_files[upstream_aux_guest_path(os.path.basename(p))] = p
        self._load_bin_targets(by_target, bins_target)

    def _load_bin_targets(
        self,
        by_target: Mapping[str, list[str]],
        bins_target: str,
    ) -> None:
        if self.bin_dir:
            if not self.targets:
                names = sorted(glob.glob(os.path.join(self.bin_dir, "*_test")))
                if not names:
                    raise RuntimeError(f"no test binaries in {self.bin_dir}")
                self.targets = [os.path.basename(n) for n in names]
            return
        if self.probe or not self.targets:
            target = "//tests/upstream:probes" if self.probe else bins_target
            bins = target_outputs(by_target, target)
            self.bin_files = {os.path.basename(p): p for p in bins}
            if not self.targets:
                self.targets = sorted(self.bin_files)
            return
        self.bin_files = {
            name: first_target_output(by_target, f"@gvisor_upstream_tests//:{self.arch}_{name}")
            for name in self.targets
        }

    def resolve_policies(self, supplemental_timeout: int, probe_timeout: int) -> None:
        assert self.upstream is not None
        self.policies = {}
        for target in self.targets:
            declared = self.upstream.targets.get(target)
            if self.probe:
                policy = TargetPolicy(
                    timeout_seconds=probe_timeout,
                    shard_count=1,
                    one_sandbox=True,
                    budget_source="standalone-probe",
                )
            elif declared is None:
                if supplemental_timeout <= 0:
                    raise ValueError(
                        f"{target} has no upstream syscall_test declaration; give --supplemental-timeout"
                    )
                policy = TargetPolicy(
                    timeout_seconds=supplemental_timeout,
                    shard_count=1,
                    one_sandbox=True,
                    budget_source="supplemental-explicit",
                )
            else:
                policy = declared
            if policy.timeout_seconds <= 0:
                raise ValueError(f"{target}: execution budget must be positive")
            self.policies[target] = policy

    def base_spec(self, target: str, *arguments: str) -> dict[str, Any]:
        support = (
            "32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,INT3:TRUE,VSYSCALL:TRUE,POINTER_AUTH:FALSE"
            if self.arch == "x86_64"
            else "32BIT:FALSE,ALIGNMENT_CHECK:FALSE,MULTIPROCESS:TRUE,INT3:FALSE,VSYSCALL:FALSE,POINTER_AUTH:FALSE"
        )
        environment = [
            "TEST_ON_GVISOR=systrap",
            "GVISOR_NETWORK=none",
            "GVISOR_RUNTIME=runsc",
            "IOURING_ENABLED=FALSE",
            "GVISOR_SAVE_TEST=FALSE",
            "TEST_TMPDIR=/tmp",
            "RUNFILES_DIR=/",
            "TEST_SRCDIR=/",
            "TEST_WORKSPACE=_main",
            f"GVISOR_PLATFORM_SUPPORT={support}",
            *self.env,
        ]
        capabilities = {
            cap_field: list(ALL_CAPABILITIES)
            for cap_field in ("bounding", "effective", "inheritable", "permitted", "ambient")
        }
        annotations = {
            "dev.gvisor.flag.allow-suid": "true",
            "dev.gvisor.flag.allow-packet-socket-write": "true",
            "dev.gvisor.flag.network": "none",
        }
        if target in EXTRA_NIC_TARGETS:
            annotations["dev.asl.network.extra-nics"] = "5"
        mounts = [
            {"destination": dst, "type": fs_type}
            for dst, fs_type in (
                ("/proc", "proc"),
                ("/sys", "sysfs"),
                ("/tmp", "tmpfs"),
                ("/dev", "devtmpfs"),
                ("/dev/pts", "devpts"),
                ("/dev/shm", "tmpfs"),
                ("/dev/mqueue", "mqueue"),
            )
        ]
        if target == "cgroup_test":
            mounts.append({"destination": "/sys/fs/cgroup", "type": "cgroup"})
        elif target == "cgroup2_test":
            mounts.append({"destination": "/sys/fs/cgroup", "type": "cgroup2"})
        return {
            "ociVersion": "1.0.2",
            "hostname": "rosetta",
            "root": {"path": self.root_dir},
            "process": {
                "args": [f"/bin/{target}", *arguments],
                "env": environment,
                "cwd": "/",
                "capabilities": capabilities,
            },
            "annotations": annotations,
            "mounts": mounts,
        }

    def _dexopt(self, ws: DeviceWorkspace) -> str:
        dump = ws.adb.output("shell", "dumpsys", "package", APP_PACKAGE)
        match = _DEXOPT_DUMPSYS_RE.search(dump)
        if match:
            return match.group(1)
        apk = ws.adb.apk_path(APP_PACKAGE)
        odex = os.path.join(os.path.dirname(apk), "oat", "arm64", "base.odex")
        header = ws.adb.output("shell", "oatdump", "--header-only", f"--oat-file={odex}")
        filt = _OATDUMP_FILTER_RE.search(header)
        if not filt:
            raise RuntimeError(f"{odex}: no compiler-filter in OAT header")
        return filt.group(1)

    def _freeze(self, ws: DeviceWorkspace) -> dict[str, Any]:
        assert self.upstream is not None
        path = os.path.join(self.ctx.report, "freeze.json")
        if os.path.exists(path):
            raise RuntimeError(
                f"{path} exists: frozen runs are not overwritten; use a new --report"
            )
        smaps = ws.adb.shell("cat", "/proc/self/smaps")
        page_size = parse_kernel_page_size(smaps)
        online = ws.adb.shell("cat", "/sys/devices/system/cpu/online")
        elf = {t: file_digest(self.target_path(t)) for t in self.targets}
        inputs: dict[str, str] = {}
        for coll in (self.rootfs_files, self.aux_files):
            for guest_path, host_path in coll.items():
                inputs[guest_path] = file_digest(host_path)
        try:
            cli_digest = file_digest(self.cli)
        except OSError as exc:
            raise RuntimeError(
                f"cli: {exc}; build it with bazel build //devtools/python/cli:devtools"
            ) from exc
        apk_digest = ws.adb.installed_sha256(APP_PACKAGE)
        dexopt_status = self._dexopt(ws)
        diff_res = subprocess.run(
            ["git", "-C", self.ctx.root, "diff", "--submodule=diff"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            check=False,
        )
        diff_sha = hashlib.sha256(diff_res.stdout).hexdigest()
        record: dict[str, Any] = {
            "device": self.ctx.serial,
            "arch": self.arch,
            "execution_policy": self.upstream.frozen,
            "target_policy": self.policies,
            "jobs": self.jobs,
            "gtest_filter": self.gtest_filter or None,
            "targets": list(self.targets),
            "kind": "probe" if self.probe else "upstream",
            "apk": apk_digest,
            "dexopt": dexopt_status,
            "cli": cli_digest,
            "elf": elf,
            "rootfs_inputs": inputs,
            "api": ws.adb.getprop("ro.build.version.sdk"),
            "kernel": ws.adb.shell("uname", "-a"),
            "cpus": _count_online_cpus(online),
            "cpu_online": online,
            "page_size": page_size,
            "source": git_head(self.ctx.root),
            "source_diff": diff_sha,
        }
        if self.fixture_targets():
            record["test_apk"] = ws.adb.installed_sha256(TEST_PACKAGE)
        write_json(path, record)
        return record

    def _check_unchanged(self, ws: DeviceWorkspace, frozen: Mapping[str, Any]) -> None:
        if ws.adb.installed_sha256(APP_PACKAGE) != frozen["apk"]:
            raise RuntimeError("the installed APK changed during the run")
        if "test_apk" in frozen and ws.adb.installed_sha256(TEST_PACKAGE) != frozen["test_apk"]:
            raise RuntimeError("the installed test APK changed during the run")
        elf_map: Mapping[str, str] = frozen["elf"]
        for target, digest in elf_map.items():
            if file_digest(self.target_path(target)) != digest:
                raise RuntimeError(f"original ELF {target} changed during the run")

    def _summarize(self, frozen: Mapping[str, Any], reports: Sequence[TargetReport]) -> int:
        scopes: dict[str, dict[str, Any]] = {}
        failed: list[str] = []
        for report in reports:
            src = self.policies[report.target].budget_source
            scope = scopes.setdefault(src, {"total": 0, "pass": 0, "targets": []})
            scope["total"] += 1
            scope["targets"].append(report.target)
            if report.rc == 0:
                scope["pass"] += 1
            else:
                failed.append(report.target)
        failed.sort()
        summary = {
            "total": len(reports),
            "pass": len(reports) - len(failed),
            "failed": failed,
            "apk": frozen["apk"],
            "cli": frozen["cli"],
            "targets": reports,
            "scopes": scopes,
        }
        write_json(os.path.join(self.ctx.report, "summary.json"), summary)
        page_kib = int(frozen["page_size"]) // 1024
        print(
            f"{self.arch} {page_kib} KiB: pass={summary['pass']} fail={len(failed)} "
            f"total={summary['total']}; results: {self.ctx.report}"
        )
        return len(failed)

    def execute(self) -> int:
        with DeviceWorkspace.open(self.ctx) as ws:
            frozen = self._freeze(ws)
            stage_upstream_rootfs(
                self.ctx,
                ws,
                private_dir=self.private_dir,
                rootfs_files=self.rootfs_files,
                aux_files=self.aux_files,
                targets=self.targets,
                target_path=self.target_path,
            )
            executor = ShardExecutor(
                self.ctx,
                cli=self.cli,
                run_id=self.run_id,
                jobs=self.jobs,
                gtest_filter=self.gtest_filter,
                probe=self.probe,
                epoch_monotonic=self.epoch,
                base_spec_fn=self.base_spec,
            )
            plans: list[UpstreamPlan] = parallel_map(
                self.targets,
                self.jobs,
                lambda t: executor.prepare(t, self.policies[t]),
            )
            by_target = {p.target: p for p in plans}
            external = self.fixture_targets()
            reports: list[TargetReport] = []
            if external:
                reports.extend(
                    run_fixtures(
                        self.ctx,
                        ws,
                        external,
                        by_target,
                        self.policies,
                        jobs=self.jobs,
                        gtest_filter=self.gtest_filter,
                        base_spec_fn=self.base_spec,
                    )
                )
                # Instrumentation stops the package on exit; open MainShellActivity before CLI runs.
                ws.start_main_activity()
            external_set = set(external)
            remaining = [p for p in plans if p.target not in external_set]
            reports.extend(executor.run_targets(remaining))
            self._check_unchanged(ws, frozen)
            return self._summarize(frozen, reports)


def run_upstream_with_bins(
    ctx: DeviceContext,
    *,
    arch: str = "arm64",
    jobs: int = 2,
    gtest_filter: str = "",
    supplemental_timeout: int = 0,
    probe: bool = False,
    bin_dir: str = "",
    probe_timeout: int = 300,
    env_vars: Sequence[str] = (),
    targets: Sequence[str] = (),
    bin_files: Mapping[str, str] | None = None,
) -> None:
    private_dir = f"files/upstream-rootfs-{arch}"
    runner = UpstreamRun(
        ctx=ctx,
        arch=arch,
        jobs=jobs,
        gtest_filter=gtest_filter,
        probe=probe,
        bin_dir=bin_dir,
        env=list(env_vars),
        targets=list(targets),
        bin_files=dict(bin_files) if bin_files else {},
        private_dir=private_dir,
        root_dir=f"/data/user/0/{APP_PACKAGE}/{private_dir}",
        cli=ctx.cli(),
        run_id=str(time.time_ns()),
    )
    runner.prepare_inputs()
    runner.resolve_policies(supplemental_timeout, probe_timeout)
    failed = runner.execute()
    check_exit_code(min(failed, 1))
