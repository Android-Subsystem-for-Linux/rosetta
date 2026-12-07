"""OCI spec builder, network annotation merging, and SandboxOptions parser."""

from __future__ import annotations

import json
import os
import posixpath
import re
from collections.abc import Sequence
from typing import Any

from google.protobuf import text_format
from google.protobuf.message import Message
from sandboxexec.proto import sandbox_options_pb2

from .io_util import DevToolsError, message_of

# Must match core/pkg/sentry/gateway/config.go.
NETWORK_ANNOTATION = "dev.gvisor.flag.network"
PORTS_ANNOTATION = "dev.rosetta.network.ports"

JsonDict = dict[str, Any]


def absolute_path(target: str) -> str:
    return os.path.abspath(target)


def clean_posix_path(target: str) -> str:
    if target == "":
        return "."
    norm = posixpath.normpath(target)
    if norm.startswith("//") and not norm.startswith("///"):
        norm = re.sub(r"^/+", "/", norm)
    return norm


def parse_network_mode(value: str) -> bool:
    if value == "sandbox":
        return True
    if value == "none":
        return False
    if value == "host":
        raise DevToolsError("不支持 host 网络：Android 的 App UID 不能接管宿主网卡")
    raise DevToolsError(f'未知的网络模式 "{value}"，可用 sandbox 或 none')


def merge_network_annotation(annotations: dict[str, str], network: str) -> dict[str, str]:
    if network == "":
        return annotations
    current = annotations.get(NETWORK_ANNOTATION)
    if current is not None and current != network:
        raise DevToolsError(
            f"--network={network} 与 annotation {NETWORK_ANNOTATION}={current} 冲突"
        )
    merged = dict(annotations)
    merged[NETWORK_ANNOTATION] = network
    return merged


def apply_network_to_bundle_json(spec_json: str, network: str) -> str:
    if network == "":
        return spec_json
    try:
        doc: Any = json.loads(spec_json)
    except Exception as exc:
        raise DevToolsError(message_of(exc)) from exc
    if not isinstance(doc, dict):
        raise DevToolsError("config.json is not an object")

    annotations: dict[str, str] = {}
    existing = doc.get("annotations")
    if existing is not None:
        if not isinstance(existing, dict):
            raise DevToolsError("annotations: must be a JSON object")
        for key, val in existing.items():
            if not isinstance(val, str):
                raise DevToolsError(f'annotations: value for "{key}" must be a string')
            annotations[str(key)] = val

    doc["annotations"] = merge_network_annotation(annotations, network)
    return json.dumps(doc, separators=(",", ":"), ensure_ascii=False)


def build_base_oci_spec(rootfs: str, cwd: str, args: Sequence[str]) -> JsonDict:
    return {
        "ociVersion": "1.0.2",
        "root": {"path": rootfs, "readonly": True},
        "process": {
            "args": list(args),
            "cwd": cwd,
            "env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
        },
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc"},
            {"destination": "/dev", "type": "devtmpfs", "source": "devtmpfs"},
            {"destination": "/dev/pts", "type": "devpts", "source": "devpts"},
            {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs"},
        ],
        "linux": {
            "namespaces": [
                {"type": "pid"},
                {"type": "mount"},
                {"type": "uts"},
                {"type": "ipc"},
                {"type": "network"},
            ],
        },
    }


def read_bundle_config(bundle_dir: str) -> tuple[str, str]:
    file_path = os.path.join(absolute_path(bundle_dir), "config.json")
    try:
        with open(file_path, "r", encoding="utf-8") as f:
            return file_path, f.read()
    except OSError as exc:
        raise DevToolsError(f'读取配置 "{file_path}": {message_of(exc)}') from exc


def write_spec_file(bundle_dir: str, spec: JsonDict) -> None:
    file_path = os.path.join(absolute_path(bundle_dir), "config.json")
    payload = (json.dumps(spec, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    try:
        fd = os.open(file_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            with os.fdopen(fd, "wb") as f:
                f.write(payload)
        except Exception:
            try:
                os.close(fd)
            except OSError:
                pass
            raise
    except OSError as exc:
        raise DevToolsError(f'runsc spec: 创建 "{file_path}": {message_of(exc)}') from exc


def _has_unknown_fields(msg: Message) -> bool:
    before = msg.SerializeToString()
    clone = type(msg)()
    clone.ParseFromString(before)
    # types-protobuf omits Message.DiscardUnknownFields() even though protobuf runtime provides it.
    clone.DiscardUnknownFields()  # type: ignore[attr-defined]
    return len(clone.SerializeToString()) != len(before)


def parse_sandbox_options_textproto(text: str) -> sandbox_options_pb2.SandboxOptions:
    opts = sandbox_options_pb2.SandboxOptions()
    text_format.Parse(text, opts, allow_unknown_extension=False, allow_unknown_field=False)
    return opts


def read_sandbox_options_file(file_path: str) -> sandbox_options_pb2.SandboxOptions:
    """Parse SandboxOptions from textproto or binary Protobuf, rejecting unknown fields."""
    try:
        with open(file_path, "rb") as f:
            raw = f.read()
    except OSError as exc:
        raise DevToolsError(f"runsc sandboxexec: {message_of(exc)}") from exc

    text_err = ""
    try:
        text = raw.decode("utf-8")
        return parse_sandbox_options_textproto(text)
    except Exception as exc:
        text_err = message_of(exc)

    bin_opts = sandbox_options_pb2.SandboxOptions()
    try:
        bin_opts.ParseFromString(raw)
    except Exception as exc:
        raise DevToolsError(
            f'runsc sandboxexec: 解析 "{file_path}": textproto: {text_err}; '
            f"binary: {message_of(exc)}"
        ) from exc

    if _has_unknown_fields(bin_opts):
        raise DevToolsError(f'runsc sandboxexec: "{file_path}" 包含未知的 Protobuf 字段')
    return bin_opts


def apply_networking_options(
    spec: JsonDict,
    net_opts: sandbox_options_pb2.NetworkingOptions,
) -> None:
    if len(net_opts.domain_allowlist) + len(net_opts.domain_denylist) != 0:
        raise DevToolsError("不支持域名规则")
    if len(net_opts.port_mappings) != 0 and not net_opts.enable_external_networking:
        raise DevToolsError("端口映射需要 enable_external_networking")

    existing_ann = spec.get("annotations")
    annotations: dict[str, str] = dict(existing_ann) if isinstance(existing_ann, dict) else {}
    annotations[NETWORK_ANNOTATION] = "sandbox" if net_opts.enable_external_networking else "none"

    ports: list[str] = []
    for mapping in net_opts.port_mappings:
        host_port = int(mapping.host_port)
        sandbox_port = int(mapping.sandbox_port)
        if host_port == 0 or host_port > 65535 or sandbox_port == 0 or sandbox_port > 65535:
            raise DevToolsError(f"端口映射 {host_port}:{sandbox_port} 超出 1 到 65535")
        if mapping.port_mapping_type == sandbox_options_pb2.PortMapping.PORT_MAPPING_TYPE_TCP:
            proto = "tcp"
        elif mapping.port_mapping_type == sandbox_options_pb2.PortMapping.PORT_MAPPING_TYPE_UDP:
            proto = "udp"
        else:
            raise DevToolsError(f"端口映射类型 {mapping.port_mapping_type} 不支持")
        ports.append(f"127.0.0.1:{host_port}:{sandbox_port}/{proto}")

    if ports:
        annotations[PORTS_ANNOTATION] = ",".join(ports)
    spec["annotations"] = annotations


def apply_sandbox_options(
    spec: JsonDict,
    options: sandbox_options_pb2.SandboxOptions,
) -> None:
    if (
        options.stdout_file != ""
        or options.stderr_file != ""
        or options.HasField("debug_options")
        or options.start_timeout_ms != 0
    ):
        raise DevToolsError("不支持 stdout_file、stderr_file、debug_options 或 start_timeout_ms")

    if options.HasField("networking_options"):
        apply_networking_options(spec, options.networking_options)

    env: dict[str, str] = {}
    for item in options.env_vars:
        name = item.name
        if name == "" or "=" in name or "\x00" in name:
            raise DevToolsError(f'无效的环境变量名 "{name}"')
        kind = item.WhichOneof("policy_or_value")
        if kind == "value":
            env[name] = item.value
        elif kind == "policy":
            if item.policy == sandbox_options_pb2.EnvVar.ENV_VAR_POLICY_FORWARD:
                inherited = os.environ.get(name)
                if inherited is not None:
                    env[name] = inherited
            elif item.policy == sandbox_options_pb2.EnvVar.ENV_VAR_POLICY_UNSET:
                env.pop(name, None)
            else:
                raise DevToolsError(f'环境变量 "{name}" 的策略 {item.policy} 不支持')
        else:
            raise DevToolsError(f'环境变量 "{name}" 缺少值或策略')

    proc: JsonDict = spec["process"]
    proc["env"] = [f"{k}={env[k]}" for k in sorted(env.keys())]

    mounts: list[JsonDict] = spec["mounts"]
    for mount in options.mounts:
        target = clean_posix_path(mount.target)
        if not posixpath.isabs(target) or target == "/":
            raise DevToolsError(f'无效的挂载目标 "{mount.target}"；根目录用 --rootfs 指定')
        entry: JsonDict = {"destination": target}
        mkind = mount.WhichOneof("mount")
        if mkind == "host_mount":
            source = mount.host_mount.host_path
            if not posixpath.isabs(source):
                raise DevToolsError(f'bind 源 "{source}" 不是 Android 绝对路径')
            entry["type"] = "bind"
            entry["source"] = source
            if not (mount.host_mount.HasField("options") and mount.host_mount.options.passthrough):
                entry["options"] = ["ro"]
        elif mkind == "sandbox_tmpfs_mount":
            entry["type"] = "tmpfs"
            entry["source"] = "tmpfs"
        else:
            raise DevToolsError(f'挂载 "{target}" 缺少 host_mount 或 sandbox_tmpfs_mount')
        mounts.append(entry)
