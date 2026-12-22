"""Structural AST sync checks between android_versions.bzl and Bzlmod declarations."""

from __future__ import annotations

import ast
import pathlib
import re

from bazel.lint import dep_policy

_ARTIFACT_CHECKS = {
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
    if ktlint_match := _KTLINT_URL_RE.search(url):
        seen["ktlint"] = True
        dir_ver, file_ver = ktlint_match.groups()
        _require_eq(
            versions, versions_path, src_path, f"{name} URL dir", dir_ver, "KTLINT_VERSION", errors
        )
        _require_eq(
            versions,
            versions_path,
            src_path,
            f"{name} URL artifact",
            file_ver,
            "KTLINT_VERSION",
            errors,
        )
    if grpc_match := _GRPC_JAVA_URL_RE.search(url):
        seen["grpc_java"] = True
        dir_ver, file_ver = grpc_match.groups()
        _require_eq(
            versions, versions_path, src_path, f"{name} URL dir", dir_ver, "GRPC_VERSION", errors
        )
        _require_eq(
            versions,
            versions_path,
            src_path,
            f"{name} URL artifact",
            file_ver,
            "GRPC_VERSION",
            errors,
        )


def _check_maven_call(
    src_path: pathlib.Path,
    call: ast.Call,
    versions: dict[str, str],
    versions_path: pathlib.Path,
    errors: list[str],
) -> None:
    if not isinstance(call.func, ast.Attribute):
        return
    attr = call.func.attr
    if attr == "kotlinc_version":
        _require_eq(
            versions,
            versions_path,
            src_path,
            "kt_ext.kotlinc_version",
            dep_policy.str_arg(call, -1, "version"),
            "KOTLIN_VERSION",
            errors,
        )
    elif attr == "artifact":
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
                key = _ARTIFACT_CHECKS.get(coord)
                if key:
                    _require_eq(
                        versions, versions_path, src_path, f"maven {coord}", parts[2], key, errors
                    )


def check_android_versions_sync(
    module_path: pathlib.Path,
    versions_path: pathlib.Path,
    errors: list[str],
    module_files: list[tuple[pathlib.Path, str, ast.Module]] | None = None,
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

    seen = {"ktlint": False, "grpc_java": False}
    for src_path, _src, tree in module_files:
        env = _collect_str_env(tree)
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            _check_url_versions(src_path, node, env, versions, versions_path, errors, seen)
            _check_maven_call(src_path, node, versions, versions_path, errors)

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
