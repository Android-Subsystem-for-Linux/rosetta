"""Regression tests for parse_winetest_module in tests/images/compat/wine/asl-wine-selftest."""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any


def _extract_parse_winetest_module(selftest_path: Path) -> str:
    text = selftest_path.read_text(encoding="utf-8")
    match = re.search(
        r"^parse_winetest_module\(\)\s*\{.*?^\}$",
        text,
        flags=re.MULTILINE | re.DOTALL,
    )
    if match is None:
        raise AssertionError(f"failed to locate parse_winetest_module() in {selftest_path}")
    return match.group(0)


def _run_parser(
    fn_body: str,
    known_path: Path,
    jq_path: Path,
    *,
    arch: str,
    module: str,
    rc: int,
    stdout_text: str,
) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as tmpdir:
        bin_dir = Path(tmpdir, "bin")
        bin_dir.mkdir()
        (bin_dir / "jq").symlink_to(jq_path)
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
        out_file = Path(tmpdir, "winetest.out")
        out_file.write_text(stdout_text, encoding="utf-8")
        script = f'{fn_body}\nWT_KNOWN="$1"\nparse_winetest_module "$2" "$3" "$4" "$5"\n'
        proc = subprocess.run(
            [
                "sh",
                "-eu",
                "-c",
                script,
                "winetest_parser_test",
                str(known_path),
                arch,
                module,
                str(rc),
                str(out_file),
            ],
            check=False,
            capture_output=True,
            env=env,
            text=True,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"parse_winetest_module failed (rc={proc.returncode}):\n"
                f"stdout={proc.stdout}\nstderr={proc.stderr}"
            )
        parsed = json.loads(proc.stdout)
        if not isinstance(parsed, dict):
            raise AssertionError(f"expected JSON object, got {parsed!r}")
        return parsed


def _check_shell_syntax(selftest_path: Path) -> None:
    proc = subprocess.run(
        ["sh", "-n", str(selftest_path)],
        check=False,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise AssertionError(f"sh -n failed for {selftest_path}:\n{proc.stderr}")


def _check_completed_blocked_unknown_failures(
    fn_body: str,
    known_path: Path,
    jq_path: Path,
) -> None:
    # Completed blocked module with 5 unknown failures (rc=5) must fail, never false-pass.
    for arch, module in (("x64", "virtual"), ("x86", "virtual"), ("x64", "exception")):
        lines = [f"{module}.c:123: Test failed: unexpected result {i}" for i in range(1, 6)]
        lines.append(
            f"0008:{module}: 100 tests executed (0 marked as todo, 0 as flaky, 5 failures), "
            "0 skipped."
        )
        res = _run_parser(
            fn_body,
            known_path,
            jq_path,
            arch=arch,
            module=module,
            rc=5,
            stdout_text="\n".join(lines) + "\n",
        )
        assert res["status"] == "fail", f"{arch}:{module} expected fail, got {res}"
        assert res["summary_found"] is True
        assert res["failures"] == 5
        assert res["unknown_failures_count"] == 5
        assert res["blocked_reason"] is None


def _check_upstream_blocked_crashes_and_over_budget(
    fn_body: str,
    known_path: Path,
    jq_path: Path,
) -> None:
    # Genuine upstream-blocked crashes (no main summary, rc=5, within known-failure budgets).
    for arch in ("x64", "x86"):
        res = _run_parser(
            fn_body, known_path, jq_path, arch=arch, module="virtual", rc=5, stdout_text=""
        )
        assert res["status"] == "known_blocked_upstream", res
        assert res["summary_found"] is False
        assert res["blocked_max_unknown_failures"] == 0
        assert res["blocked_reason"]

    # x64:exception deterministic pre-crash baseline (2 known + 86 unknown) stays within budget 86;
    # 87 unknown failures immediately fails, and all 86 diagnostic lines are preserved (cap >= 200).
    base_exc_lines = [
        "exception.c:6587: Tests skipped: XState legacy FP is not supported.",
        "exception.c:3199: Test failed: debug registers broken",
        "exception.c:3410: Test failed: expected 3 single step exceptions, got 0",
    ]
    exc_86 = base_exc_lines + [
        f"exception.c:{3000 + i}: Test failed: pre-crash diagnostic {i}" for i in range(86)
    ]
    res = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x64",
        module="exception",
        rc=5,
        stdout_text="\n".join(exc_86) + "\n",
    )
    assert res["status"] == "known_blocked_upstream", res
    assert res["summary_found"] is False
    assert res["known_failures_count"] == 2
    assert res["unknown_failures_count"] == 86
    assert res["blocked_max_unknown_failures"] == 86
    assert len(res["failure_lines"]) == 86

    exc_87 = [*exc_86, "exception.c:9999: Test failed: new regression"]
    res_over = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x64",
        module="exception",
        rc=5,
        stdout_text="\n".join(exc_87) + "\n",
    )
    assert res_over["status"] == "fail", res_over
    assert res_over["unknown_failures_count"] == 87
    assert res_over["blocked_reason"] is None

    # Exceeding known-failure budget even before an upstream rc=5 crash must fail.
    over_budget_crash = "\n".join(
        [
            "exception.c:3199: Test failed: debug registers broken",
            "exception.c:3199: Test failed: debug registers broken",
        ]
    )
    res = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x64",
        module="exception",
        rc=5,
        stdout_text=over_budget_crash + "\n",
    )
    assert res["status"] == "fail", res
    assert len(res["over_budget_rules"]) == 1


def _check_child_summary_before_incomplete_main(
    fn_body: str,
    known_path: Path,
    jq_path: Path,
) -> None:
    # Child-process summary followed by main failures & timeout/crash must not set summary_found.
    child_then_incomplete = "\n".join(
        [
            "03e8:exception: 243 tests executed (2 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "045c:exception: 7 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "exception.c:1348: Test failed: got 0x40010027.",
        ]
    )
    res_timeout = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x86",
        module="exception",
        rc=124,
        stdout_text=child_then_incomplete + "\n",
    )
    assert res_timeout["status"] == "fail", res_timeout
    assert res_timeout["summary_found"] is False
    assert res_timeout["executed"] == 0

    res_blocked_after_child = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x64",
        module="exception",
        rc=5,
        stdout_text=child_then_incomplete + "\n",
    )
    assert res_blocked_after_child["status"] == "known_blocked_upstream", res_blocked_after_child
    assert res_blocked_after_child["summary_found"] is False


def _check_multiprocess_complete_summary(fn_body: str, known_path: Path, jq_path: Path) -> None:
    # Multi-process complete run uses the final main-process summary (with CRLF + blank line).
    multi_proc_done = "\r\n".join(
        [
            "03e4:exception: 243 tests executed (2 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "0458:exception: 7 tests executed (0 marked as todo, 0 as flaky, 0 failures), 0 skipped.",
            "exception.c:326: Test failed: expected trap.",
            "03a0:exception: 4197 tests executed (13 marked as todo, 0 as flaky, 1 failure), 0 skipped.",
            "",
        ]
    )
    res_done = _run_parser(
        fn_body,
        known_path,
        jq_path,
        arch="x86",
        module="exception",
        rc=1,
        stdout_text=multi_proc_done,
    )
    assert res_done["status"] == "pass_known_failures", res_done
    assert res_done["summary_found"] is True
    assert res_done["executed"] == 4197
    assert res_done["failures"] == 1
    assert res_done["known_failures_count"] == 1
    assert res_done["unknown_failures_count"] == 0


def _check_blocked_rejects_unknown_and_trailing_summary(
    fn_body: str,
    known_path: Path,
    jq_path: Path,
) -> None:
    # virtual has max_unknown_failures=0: even 1 or 5 unknown failures without a summary must fail.
    for arch in ("x64", "x86"):
        res_one = _run_parser(
            fn_body,
            known_path,
            jq_path,
            arch=arch,
            module="virtual",
            rc=5,
            stdout_text="virtual.c:1234: Test failed: ordinary regression\n",
        )
        assert res_one["status"] == "fail", res_one
        assert res_one["unknown_failures_count"] == 1

        five_lines = [
            f"virtual.c:{123 + i}: Test failed: unexpected result {i + 1}" for i in range(5)
        ]
        res_none = _run_parser(
            fn_body,
            known_path,
            jq_path,
            arch=arch,
            module="virtual",
            rc=5,
            stdout_text="\n".join(five_lines) + "\n",
        )
        assert res_none["status"] == "fail", res_none
        assert res_none["unknown_failures_count"] == 5

        trailing = [
            *five_lines,
            "0008:virtual: 100 tests executed (0 marked as todo, 0 as flaky, 5 failures), 0 skipped.",
            "log tail",
        ]
        res_trailing = _run_parser(
            fn_body,
            known_path,
            jq_path,
            arch=arch,
            module="virtual",
            rc=5,
            stdout_text="\n".join(trailing) + "\n",
        )
        assert res_trailing["status"] == "fail", res_trailing
        assert res_trailing["summary_found"] is False

    # Trailing non-test log after a summary must never promote to known_blocked_upstream,
    # even when unknown_failures_count == 0 (e.g., x64:exception with failing or clean summary + noise).
    for summary_failures in (5, 0):
        noisy = "\n".join(
            [
                f"0008:exception: 100 tests executed (0 marked as todo, 0 as flaky, "
                f"{summary_failures} failures), 0 skipped.",
                "log tail",
            ]
        )
        res_exc_tail = _run_parser(
            fn_body,
            known_path,
            jq_path,
            arch="x64",
            module="exception",
            rc=5,
            stdout_text=noisy + "\n",
        )
        assert res_exc_tail["status"] == "fail", res_exc_tail
        assert res_exc_tail["summary_found"] is False


def _run_all_cases(fn_body: str, known_path: Path, jq_path: Path) -> None:
    _check_completed_blocked_unknown_failures(fn_body, known_path, jq_path)
    _check_upstream_blocked_crashes_and_over_budget(fn_body, known_path, jq_path)
    _check_blocked_rejects_unknown_and_trailing_summary(fn_body, known_path, jq_path)
    _check_child_summary_before_incomplete_main(fn_body, known_path, jq_path)
    _check_multiprocess_complete_summary(fn_body, known_path, jq_path)


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description="Test asl-wine-selftest winetest parser gate.")
    parser.add_argument("--selftest", required=True)
    parser.add_argument("--known", required=True)
    parser.add_argument("--jq", required=True)
    args = parser.parse_args(argv)

    selftest_path = Path(args.selftest)
    known_path = Path(args.known)
    jq_path = Path(args.jq).resolve()
    if not jq_path.is_file():
        raise AssertionError(f"resolved jq binary not found: {jq_path}")
    _check_shell_syntax(selftest_path)
    fn_body = _extract_parse_winetest_module(selftest_path)
    _run_all_cases(fn_body, known_path, jq_path)
    print("OK: asl-wine-selftest parse_winetest_module gate regression tests passed.")


if __name__ == "__main__":
    main(sys.argv[1:])
