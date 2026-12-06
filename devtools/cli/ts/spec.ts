import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import {
  EnvVar_EnvVarPolicy,
  PortMapping_PortMappingType,
  SandboxOptions,
  type NetworkingOptions,
} from "../build/generated/proto/sandboxexec/proto/sandbox_options";
import { DevToolsError, messageOf } from "./io";
import { parseTextProto } from "./prototext";

// 与 core/pkg/sentry/gateway/config.go 保持完全一致的 OCI annotation 键名。
export const NETWORK_ANNOTATION = "dev.gvisor.flag.network";
export const PORTS_ANNOTATION = "dev.rosetta.network.ports";

export type Json = Record<string, unknown>;

export function absolutePath(target: string): string {
  return path.resolve(process.cwd(), target);
}

export function cleanPosixPath(target: string): string {
  return path.normalize(target);
}

export function parseNetworkMode(value: string): boolean {
  if (value === "sandbox") {
    return true;
  }
  if (value === "none") {
    return false;
  }
  if (value === "host") {
    throw new DevToolsError("不支持 host 网络：Android 的 App UID 不能接管宿主网卡");
  }
  throw new DevToolsError(`未知的网络模式 "${value}"，可用 sandbox 或 none`);
}

/** 把 --network 写进 config.json 的 annotations，其余字段原样保留。 */
export function applyNetworkToBundleJson(specJson: string, network: string): string {
  if (network === "") {
    return specJson;
  }
  let document: unknown;
  try {
    document = JSON.parse(specJson);
  } catch (error) {
    throw new DevToolsError(messageOf(error));
  }
  if (document === null || typeof document !== "object" || Array.isArray(document)) {
    throw new DevToolsError("config.json is not an object");
  }
  const record = document as Json;
  let annotations: Record<string, string> = {};
  const existing = record["annotations"];
  if (existing !== undefined && existing !== null) {
    if (typeof existing !== "object" || Array.isArray(existing)) {
      throw new DevToolsError("annotations: must be a JSON object");
    }
    for (const [key, value] of Object.entries(existing as Record<string, unknown>)) {
      if (typeof value !== "string") {
        throw new DevToolsError(`annotations: value for "${key}" must be a string`);
      }
      annotations[key] = value;
    }
  }
  annotations = mergeNetworkAnnotation(annotations, network);
  record["annotations"] = annotations;
  return JSON.stringify(record);
}

export function mergeNetworkAnnotation(
  annotations: Record<string, string>,
  network: string,
): Record<string, string> {
  if (network === "") {
    return annotations;
  }
  const current = annotations[NETWORK_ANNOTATION];
  if (current !== undefined && current !== network) {
    throw new DevToolsError(
      `--network=${network} 与 annotation ${NETWORK_ANNOTATION}=${current} 冲突`,
    );
  }
  return { ...annotations, [NETWORK_ANNOTATION]: network };
}

export function buildBaseOciSpec(rootfs: string, cwd: string, args: readonly string[]): Json {
  return {
    ociVersion: "1.0.2",
    root: { path: rootfs, readonly: true },
    process: {
      args: [...args],
      cwd,
      env: ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
    },
    mounts: [
      { destination: "/proc", type: "proc", source: "proc" },
      { destination: "/dev", type: "devtmpfs", source: "devtmpfs" },
      { destination: "/dev/pts", type: "devpts", source: "devpts" },
      { destination: "/tmp", type: "tmpfs", source: "tmpfs" },
    ],
    linux: {
      namespaces: [
        { type: "pid" },
        { type: "mount" },
        { type: "uts" },
        { type: "ipc" },
        { type: "network" },
      ],
    },
  };
}

export function readBundleConfig(bundleDir: string): { path: string; text: string } {
  const filePath = path.join(absolutePath(bundleDir), "config.json");
  try {
    return { path: filePath, text: fs.readFileSync(filePath, "utf8") };
  } catch (error) {
    throw new DevToolsError(`读取配置 "${filePath}": ${messageOf(error)}`);
  }
}

export function writeSpecFile(bundleDir: string, spec: Json): void {
  const filePath = path.join(absolutePath(bundleDir), "config.json");
  try {
    fs.writeFileSync(filePath, JSON.stringify(spec, null, 2) + "\n", { flag: "wx", mode: 0o644 });
  } catch (error) {
    throw new DevToolsError(`runsc spec: 创建 "${filePath}": ${messageOf(error)}`);
  }
}

/** 从文件解析 SandboxOptions：支持 textproto 与二进制 Protobuf，拒绝未知字段。 */
export function readSandboxOptionsFile(filePath: string): SandboxOptions {
  let bytes: Uint8Array;
  try {
    bytes = fs.readFileSync(filePath);
  } catch (error) {
    throw new DevToolsError(`runsc sandboxexec: ${messageOf(error)}`);
  }
  const text = new TextDecoder().decode(bytes);
  let textErr: unknown;
  try {
    return parseTextProto(SandboxOptions, text);
  } catch (error) {
    textErr = error;
  }
  try {
    return SandboxOptions.fromBinary(bytes, { readUnknownField: "throw" });
  } catch (binErr) {
    const binMsg = messageOf(binErr);
    if (binMsg.includes("Unknown field")) {
      throw new DevToolsError(`runsc sandboxexec: "${filePath}" 包含未知的 Protobuf 字段`);
    }
    throw new DevToolsError(
      `runsc sandboxexec: 解析 "${filePath}": textproto: ${messageOf(textErr)}; binary: ${binMsg}`,
    );
  }
}

/** 把 networking_options 转成 annotations；只支持 sandbox/none 与端口映射。 */
export function applyNetworkingOptions(spec: Json, netOpts: NetworkingOptions): void {
  if (netOpts.domainAllowlist.length + netOpts.domainDenylist.length !== 0) {
    throw new DevToolsError("不支持域名规则");
  }
  if (netOpts.portMappings.length !== 0 && !netOpts.enableExternalNetworking) {
    throw new DevToolsError("端口映射需要 enable_external_networking");
  }
  const annotations = (spec["annotations"] as Record<string, string> | undefined) ?? {};
  annotations[NETWORK_ANNOTATION] = netOpts.enableExternalNetworking ? "sandbox" : "none";
  const ports: string[] = [];
  for (const mapping of netOpts.portMappings) {
    if (
      mapping.hostPort === 0 ||
      mapping.hostPort > 65535 ||
      mapping.sandboxPort === 0 ||
      mapping.sandboxPort > 65535
    ) {
      throw new DevToolsError(
        `端口映射 ${mapping.hostPort}:${mapping.sandboxPort} 超出 1 到 65535`,
      );
    }
    let proto: string;
    if (mapping.portMappingType === PortMapping_PortMappingType.TCP) {
      proto = "tcp";
    } else if (mapping.portMappingType === PortMapping_PortMappingType.UDP) {
      proto = "udp";
    } else {
      throw new DevToolsError(`端口映射类型 ${mapping.portMappingType} 不支持`);
    }
    ports.push(`127.0.0.1:${mapping.hostPort}:${mapping.sandboxPort}/${proto}`);
  }
  if (ports.length > 0) {
    annotations[PORTS_ANNOTATION] = ports.join(",");
  }
  spec["annotations"] = annotations;
}

/** 应用 SandboxOptions：环境变量、挂载与网络；不支持的字段直接报错。 */
export function applySandboxOptions(spec: Json, options: SandboxOptions): void {
  if (
    options.stdoutFile !== "" ||
    options.stderrFile !== "" ||
    options.debugOptions !== undefined ||
    options.startTimeoutMs !== 0n
  ) {
    throw new DevToolsError("不支持 stdout_file、stderr_file、debug_options 或 start_timeout_ms");
  }
  if (options.networkingOptions !== undefined) {
    applyNetworkingOptions(spec, options.networkingOptions);
  }

  const env = new Map<string, string>();
  for (const item of options.envVars) {
    const name = item.name;
    if (name === "" || name.includes("=") || name.includes("\0")) {
      throw new DevToolsError(`无效的环境变量名 "${name}"`);
    }
    switch (item.policyOrValue.oneofKind) {
      case "value":
        env.set(name, item.policyOrValue.value);
        break;
      case "policy":
        if (item.policyOrValue.policy === EnvVar_EnvVarPolicy.FORWARD) {
          const inherited = process.env[name];
          if (inherited !== undefined) {
            env.set(name, inherited);
          }
        } else if (item.policyOrValue.policy === EnvVar_EnvVarPolicy.UNSET) {
          env.delete(name);
        } else {
          throw new DevToolsError(`环境变量 "${name}" 的策略 ${item.policyOrValue.policy} 不支持`);
        }
        break;
      default:
        throw new DevToolsError(`环境变量 "${name}" 缺少值或策略`);
    }
  }
  const sortedEnv = [...env.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  (spec["process"] as Json)["env"] = sortedEnv.map(([key, value]) => `${key}=${value}`);

  const mounts = spec["mounts"] as Json[];
  for (const mount of options.mounts) {
    const target = path.normalize(mount.target);
    if (!path.isAbsolute(target) || target === "/") {
      throw new DevToolsError(`无效的挂载目标 "${mount.target}"；根目录用 --rootfs 指定`);
    }
    const entry: Json = { destination: target };
    switch (mount.mount.oneofKind) {
      case "hostMount": {
        const source = mount.mount.hostMount.hostPath;
        if (!path.isAbsolute(source)) {
          throw new DevToolsError(`bind 源 "${source}" 不是 Android 绝对路径`);
        }
        entry["type"] = "bind";
        entry["source"] = source;
        if (mount.mount.hostMount.options?.passthrough !== true) {
          entry["options"] = ["ro"];
        }
        break;
      }
      case "sandboxTmpfsMount":
        entry["type"] = "tmpfs";
        entry["source"] = "tmpfs";
        break;
      default:
        throw new DevToolsError(`挂载 "${target}" 缺少 host_mount 或 sandbox_tmpfs_mount`);
    }
    mounts.push(entry);
  }
}
