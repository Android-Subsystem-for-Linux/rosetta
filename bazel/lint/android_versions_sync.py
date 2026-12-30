"""Structural AST sync checks between android_versions.bzl and Bzlmod declarations."""

from __future__ import annotations

import ast
import json
import pathlib
import re

from bazel.lint import dep_policy

_ARTIFACT_CHECKS = {
    "androidx.sqlite:sqlite-bundled": "ANDROIDX_SQLITE_VERSION",
    "com.android.tools.build:apksig": "AGP_VERSION",
    "com.android.tools.build:builder": "AGP_VERSION",
    "com.android.tools.build:gradle": "AGP_VERSION",
    "com.google.dagger:hilt-android": "HILT_VERSION",
    "com.google.dagger:hilt-android-gradle-plugin": "HILT_VERSION",
    "com.google.dagger:hilt-compiler": "HILT_VERSION",
    "com.google.devtools.ksp:symbol-processing-aa-embeddable": "KSP_VERSION",
    "com.google.devtools.ksp:symbol-processing-api": "KSP_VERSION",
    "com.google.devtools.ksp:symbol-processing-common-deps": "KSP_VERSION",
    "io.grpc:grpc-api": "GRPC_VERSION",
    "io.grpc:grpc-kotlin-stub": "GRPC_KOTLIN_VERSION",
    "io.grpc:grpc-okhttp": "GRPC_VERSION",
    "io.grpc:grpc-protobuf": "GRPC_VERSION",
    "io.grpc:grpc-stub": "GRPC_VERSION",
    "net.java.dev.jna:jna": "JNA_VERSION",
    "net.java.dev.jna:jna-platform": "JNA_VERSION",
    "org.jetbrains.kotlin:kotlin-bom": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-metadata-jvm": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-parcelize-runtime": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-reflect": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-stdlib": "KOTLIN_VERSION",
    "org.jetbrains.kotlin:kotlin-test-junit": "KOTLIN_VERSION",
}

_KTLINT_URL_RE = re.compile(r"/ktlint-cli/([^/]+)/ktlint-cli-([^/]+)-all\.jar$")
_GRPC_JAVA_URL_RE = re.compile(r"/protoc-gen-grpc-java/([^/]+)/protoc-gen-grpc-java-([^/-]+)-")
_QODANA_URL_RE = re.compile(
    r"/qodana/([^/]+)/qodana-QDJVMC-([0-9.]+)(?:-aarch64)?\.(?:tar\.gz|win\.zip|sit)$"
)
_SQLITE_AMALGAMATION_URL_RE = re.compile(r"/sqlite-amalgamation-(\d+)\.zip$")
_SQLITE_AMALGAMATION_PREFIX_RE = re.compile(r"^sqlite-amalgamation-(\d+)$")
_SQLITE_SPEEDTEST1_URL_RE = re.compile(r"/sqlite/sqlite/version-([^/]+)/test/speedtest1\.c$")
_DOCKER_ARG_RE = re.compile(r"^\s*ARG\s+([A-Za-z_][A-Za-z0-9_]*)=(.+?)\s*$")
_REMOTE_DEPS_FACTS_KEY = "//bazel/rules:remote_deps.bzl%remote_deps"


def _sqlite_amalgamation_code(version: str) -> str | None:
    parts = version.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        return None
    major, minor, patch = (int(p) for p in parts)
    return f"{major}{minor:02d}{patch:02d}00"


def _parse_bzl_string_constants(tree: ast.Module) -> dict[str, str]:
    values: dict[str, str] = {}
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
            and isinstance(stmt.value, ast.Constant)
            and isinstance(stmt.value.value, str)
        ):
            values[stmt.targets[0].id] = stmt.value.value
    return values


def _eval_str_expr(node: ast.AST, env: dict[str, str]) -> str | None:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name):
        return env.get(node.id)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left = _eval_str_expr(node.left, env)
        right = _eval_str_expr(node.right, env)
        if left is not None and right is not None:
            return left + right
    return None


def _collect_str_env(tree: ast.Module) -> dict[str, str]:
    env: dict[str, str] = {}
    for stmt in tree.body:
        if (
            isinstance(stmt, ast.Assign)
            and len(stmt.targets) == 1
            and isinstance(stmt.targets[0], ast.Name)
        ):
            val = _eval_str_expr(stmt.value, env)
            if val is not None:
                env[stmt.targets[0].id] = val
    return env


def _kw_value(call: ast.Call, name: str) -> ast.AST | None:
    for kw in call.keywords:
        if kw.arg == name:
            return kw.value
    return None


def _require_eq(
    versions: dict[str, str],
    versions_path: pathlib.Path,
    src_path: pathlib.Path,
    label: str,
    actual: str | None,
    key: str,
    errors: list[str],
) -> None:
    expected = versions.get(key)
    if not expected:
        errors.append(f"{versions_path}: missing expected constant {key}")
        return
    if actual != expected:
        errors.append(
            f"{src_path}: {label} has version {actual!r}, expected {key}={expected!r} "
            f"from {versions_path}"
        )


_URL_VERSION_CHECKS = (
    (_KTLINT_URL_RE, "ktlint", "KTLINT_VERSION", "KTLINT_VERSION"),
    (_GRPC_JAVA_URL_RE, "grpc_java", "GRPC_VERSION", "GRPC_VERSION"),
    (_QODANA_URL_RE, "qodana", "QODANA_MAJOR_VERSION", "QODANA_BUILD"),
)


def _check_url_versions(
    src_path: pathlib.Path,
    call: ast.Call,
    env: dict[str, str],
    versions: dict[str, str],
    versions_path: pathlib.Path,
    errors: list[str],
    seen: dict[str, bool],
) -> None:
    url_node = _kw_value(call, "url")
    if url_node is None:
        return
    url = _eval_str_expr(url_node, env)
    if url is None:
        return
    name = dep_policy.str_arg(call, -1, "name") or "<unnamed>"
    for pattern, seen_key, dir_key, file_key in _URL_VERSION_CHECKS:
        if match := pattern.search(url):
            seen[seen_key] = True
            dir_ver, file_ver = match.groups()
            _require_eq(
                versions, versions_path, src_path, f"{name} URL dir", dir_ver, dir_key, errors
            )
            _require_eq(
                versions,
                versions_path,
                src_path,
                f"{name} URL artifact",
                file_ver,
                file_key,
                errors,
            )

    if match := _SQLITE_AMALGAMATION_URL_RE.search(url):
        seen["sqlite_amalgamation"] = True
        expected_ver = versions.get("SQLITE_VERSION")
        expected_code = _sqlite_amalgamation_code(expected_ver) if expected_ver else None
        if not expected_code:
            errors.append(
                f"{versions_path}: missing or invalid constant SQLITE_VERSION={expected_ver!r}"
            )
        else:
            url_code = match.group(1)
            if url_code != expected_code:
                errors.append(
                    f"{src_path}: {name} URL has amalgamation code {url_code!r}, "
                    f"expected {expected_code!r} from SQLITE_VERSION={expected_ver!r} "
                    f"in {versions_path}"
                )
            strip_node = _kw_value(call, "strip_prefix")
            strip_val = _eval_str_expr(strip_node, env) if strip_node is not None else None
            strip_match = _SQLITE_AMALGAMATION_PREFIX_RE.match(strip_val) if strip_val else None
            strip_code = strip_match.group(1) if strip_match else strip_val
            if strip_code != expected_code:
                errors.append(
                    f"{src_path}: {name} strip_prefix has {strip_val!r}, "
                    f"expected 'sqlite-amalgamation-{expected_code}' from "
                    f"SQLITE_VERSION={expected_ver!r} in {versions_path}"
                )
    elif match := _SQLITE_SPEEDTEST1_URL_RE.search(url):
        seen["sqlite_speedtest1"] = True
        _require_eq(
            versions,
            versions_path,
            src_path,
            f"{name} speedtest1 URL",
            match.group(1),
            "SQLITE_VERSION",
            errors,
        )


def _check_maven_call(
    src_path: pathlib.Path,
    call: ast.Call,
    versions: dict[str, str],
    versions_path: pathlib.Path,
    errors: list[str],
    seen: dict[str, bool],
) -> None:
    if not isinstance(call.func, ast.Attribute):
        return
    attr = call.func.attr
    if attr == "artifact":
        group = dep_policy.str_arg(call, -1, "group")
        artifact = dep_policy.str_arg(call, -1, "artifact")
        if group == "io.grpc" and artifact == "protoc-gen-grpc-kotlin":
            _require_eq(
                versions,
                versions_path,
                src_path,
                "maven.artifact(io.grpc:protoc-gen-grpc-kotlin)",
                dep_policy.str_arg(call, -1, "version"),
                "GRPC_KOTLIN_VERSION",
                errors,
            )
        elif group == "net.java.dev.jna" and artifact == "jna":
            _require_eq(
                versions,
                versions_path,
                src_path,
                "maven.artifact(net.java.dev.jna:jna)",
                dep_policy.str_arg(call, -1, "version"),
                "JNA_VERSION",
                errors,
            )
    elif attr == "install":
        for kw in call.keywords:
            if kw.arg not in ("artifacts", "boms") or not isinstance(kw.value, ast.List):
                continue
            for elt in kw.value.elts:
                if not isinstance(elt, ast.Constant) or not isinstance(elt.value, str):
                    continue
                parts = elt.value.split(":")
                if len(parts) < 3:
                    continue
                coord = f"{parts[0]}:{parts[1]}"
                if coord == "androidx.sqlite:sqlite-bundled":
                    seen["androidx_sqlite"] = True
                key = _ARTIFACT_CHECKS.get(coord)
                if key:
                    _require_eq(
                        versions, versions_path, src_path, f"maven {coord}", parts[2], key, errors
                    )


def check_qodana_dockerfile_sync(
    dockerfile_path: pathlib.Path,
    versions_path: pathlib.Path,
    lock_path: pathlib.Path,
    errors: list[str],
    versions: dict[str, str] | None = None,
) -> None:
    """Verifies QODANA_URL and QODANA_SHA256 in the RBE Qodana Dockerfile stay synced."""
    if versions is None:
        versions_tree = ast.parse(
            versions_path.read_text(encoding="utf-8"), filename=str(versions_path)
        )
        versions = _parse_bzl_string_constants(versions_tree)

    docker_args: dict[str, str] = {}
    for line in dockerfile_path.read_text(encoding="utf-8").splitlines():
        if match := _DOCKER_ARG_RE.match(line):
            docker_args[match.group(1)] = match.group(2).strip().strip('"').strip("'")

    qodana_url = docker_args.get("QODANA_URL")
    qodana_sha = docker_args.get("QODANA_SHA256")
    if not qodana_url:
        errors.append(f"{dockerfile_path}: missing ARG QODANA_URL")
    else:
        url_match = _QODANA_URL_RE.search(qodana_url)
        if not url_match:
            errors.append(f"{dockerfile_path}: QODANA_URL={qodana_url!r} does not match Qodana URL")
        else:
            dir_ver, file_ver = url_match.groups()
            _require_eq(
                versions,
                versions_path,
                dockerfile_path,
                "ARG QODANA_URL dir",
                dir_ver,
                "QODANA_MAJOR_VERSION",
                errors,
            )
            _require_eq(
                versions,
                versions_path,
                dockerfile_path,
                "ARG QODANA_URL artifact",
                file_ver,
                "QODANA_BUILD",
                errors,
            )

    if not qodana_sha:
        errors.append(f"{dockerfile_path}: missing ARG QODANA_SHA256")
    elif qodana_url:
        lock_data = json.loads(lock_path.read_text(encoding="utf-8"))
        remote_facts = lock_data.get("facts", {}).get(_REMOTE_DEPS_FACTS_KEY, {})
        locked_sha = remote_facts.get(qodana_url) if isinstance(remote_facts, dict) else None
        if not locked_sha:
            errors.append(
                f"{dockerfile_path}: QODANA_URL={qodana_url!r} not found in {lock_path} "
                f"facts[{_REMOTE_DEPS_FACTS_KEY!r}]"
            )
        elif qodana_sha.lower() != str(locked_sha).lower():
            errors.append(
                f"{dockerfile_path}: ARG QODANA_SHA256={qodana_sha!r} drifts from "
                f"{lock_path} locked SHA-256 {locked_sha!r} for {qodana_url}"
            )


def check_android_versions_sync(
    module_path: pathlib.Path,
    versions_path: pathlib.Path,
    errors: list[str],
    module_files: list[tuple[pathlib.Path, str, ast.Module]] | None = None,
    *,
    qodana_dockerfile: pathlib.Path | None = None,
    lock_path: pathlib.Path | None = None,
) -> None:
    versions_tree = ast.parse(
        versions_path.read_text(encoding="utf-8"), filename=str(versions_path)
    )
    versions = _parse_bzl_string_constants(versions_tree)
    if module_files is None:
        module_files = []
        dep_policy.collect_module_files(
            module_path, module_path.parent, set(), module_files, errors
        )

    seen = {
        "androidx_sqlite": False,
        "grpc_java": False,
        "ktlint": False,
        "qodana": False,
        "sqlite_amalgamation": False,
        "sqlite_speedtest1": False,
    }
    for src_path, _src, tree in module_files:
        env = _collect_str_env(tree)
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            _check_url_versions(src_path, node, env, versions, versions_path, errors, seen)
            _check_maven_call(src_path, node, versions, versions_path, errors, seen)

    if versions.get("ANDROIDX_SQLITE_VERSION") and not seen["androidx_sqlite"]:
        errors.append(
            f"{module_path}: missing androidx.sqlite:sqlite-bundled Maven artifact matching "
            f"ANDROIDX_SQLITE_VERSION={versions['ANDROIDX_SQLITE_VERSION']!r}"
        )
    if versions.get("SQLITE_VERSION") and not seen["sqlite_amalgamation"]:
        errors.append(
            f"{module_path}: missing SQLite amalgamation archive URL matching "
            f"SQLITE_VERSION={versions['SQLITE_VERSION']!r}"
        )
    if versions.get("SQLITE_VERSION") and not seen["sqlite_speedtest1"]:
        errors.append(
            f"{module_path}: missing SQLite speedtest1 URL matching "
            f"SQLITE_VERSION={versions['SQLITE_VERSION']!r}"
        )

    if versions.get("KTLINT_VERSION") and not seen["ktlint"]:
        errors.append(
            f"{module_path}: missing ktlint-cli URL matching "
            f"KTLINT_VERSION={versions['KTLINT_VERSION']!r}"
        )
    if versions.get("GRPC_VERSION") and not seen["grpc_java"]:
        errors.append(
            f"{module_path}: missing protoc-gen-grpc-java URL matching "
            f"GRPC_VERSION={versions['GRPC_VERSION']!r}"
        )
    if (versions.get("QODANA_MAJOR_VERSION") or versions.get("QODANA_BUILD")) and not seen[
        "qodana"
    ]:
        errors.append(
            f"{module_path}: missing qodana-QDJVMC URL matching "
            f"QODANA_MAJOR_VERSION={versions.get('QODANA_MAJOR_VERSION')!r}, "
            f"QODANA_BUILD={versions.get('QODANA_BUILD')!r}"
        )

    if qodana_dockerfile is not None:
        if lock_path is None:
            errors.append(f"{qodana_dockerfile}: lock_path is required to verify QODANA_SHA256")
        else:
            check_qodana_dockerfile_sync(
                qodana_dockerfile, versions_path, lock_path, errors, versions=versions
            )
