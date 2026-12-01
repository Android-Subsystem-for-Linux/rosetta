import * as os from "os";
import * as sys from "rose:sys";
import { RoseError, decode, utf8 } from "./io";
import type { Message } from "./proto";

export const NETWORK_ANNOTATION = "dev.rosetta.network";
export const PORTS_ANNOTATION = "dev.rosetta.ports";

export type Json = Record<string, unknown>;

/** 纯路径语义的绝对化与 clean，避免依赖进程当前目录之外的状态。 */
export function absolutePath(path: string): string {
  const base = path.startsWith("/") ? path : `${os.getcwd()}/${path}`;
  return cleanPosixPath(base);
}

export function cleanPosixPath(path: string): string {
  if (path === "") {
    return ".";
  }
  const rooted = path.startsWith("/");
  const parts: string[] = [];
  for (const segment of path.split("/")) {
    if (segment === "" || segment === ".") {
      continue;
    }
    if (segment === "..") {
      if (parts.length > 0 && parts[parts.length - 1] !== "..") {
        parts.pop();
      } else if (!rooted) {
        parts.push("..");
      }
      continue;
    }
    parts.push(segment);
  }
  const joined = (rooted ? "/" : "") + parts.join("/");
  return joined === "" ? "." : joined;
}

export function parseNetworkMode(value: string): boolean {
  if (value === "sandbox") {
    return true;
  }
  if (value === "none") {
    return false;
  }
  if (value === "host") {
    throw new RoseError("不支持 host 网络：Android 的 App UID 不能接管宿主网卡");
  }
  throw new RoseError(`未知的网络模式 "${value}"，可用 sandbox 或 none`);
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
    throw new RoseError(error instanceof Error ? error.message : String(error));
  }
  if (document === null || typeof document !== "object" || Array.isArray(document)) {
    throw new RoseError("config.json is not an object");
  }
  const record = document as Json;
  let annotations: Record<string, string> = {};
  const existing = record["annotations"];
  if (existing !== undefined && existing !== null) {
    if (typeof existing !== "object" || Array.isArray(existing)) {
      throw new RoseError("annotations: must be a JSON object");
    }
    for (const [key, value] of Object.entries(existing as Record<string, unknown>)) {
      if (typeof value !== "string") {
        throw new RoseError(`annotations: value for "${key}" must be a string`);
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
    throw new RoseError(`--network=${network} 与 annotation ${NETWORK_ANNOTATION}=${current} 冲突`);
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
      namespaces: [{ type: "pid" }, { type: "mount" }, { type: "uts" }, { type: "ipc" }, { type: "network" }],
    },
  };
}

export function readBundleConfig(bundleDir: string): { path: string; text: string } {
  const path = `${absolutePath(bundleDir)}/config.json`;
  let bytes: ArrayBuffer;
  try {
    bytes = sys.readFile(path);
  } catch {
    throw new RoseError(`读取配置 "${path}": failed to open`);
  }
  return { path, text: decode(new Uint8Array(bytes)) };
}

export function writeSpecFile(bundleDir: string, spec: Json): void {
  const path = `${absolutePath(bundleDir)}/config.json`;
  try {
    sys.writeFile(path, utf8(JSON.stringify(spec, null, 2) + "\n"), true);
  } catch (error) {
    throw new RoseError(`创建 "${path}": ${error instanceof Error ? error.message : error}`);
  }
}

/** 把 networking_options 转成 annotations；只支持 sandbox 与端口映射。 */
export function applyNetworkingOptions(spec: Json, net: Message): void {
  const allow = asArray(net["domain_allowlist"]);
  const deny = asArray(net["domain_denylist"]);
  if (allow.length + deny.length !== 0) {
    throw new RoseError("不支持域名规则");
  }
  const mappings = asArray(net["port_mappings"]);
  const external = net["enable_external_networking"] === true;
  if (mappings.length !== 0 && !external) {
    throw new RoseError("端口映射需要 enable_external_networking");
  }
  const annotations = (spec["annotations"] as Record<string, string> | undefined) ?? {};
  annotations[NETWORK_ANNOTATION] = external ? "sandbox" : "none";
  const ports: string[] = [];
  for (const item of mappings) {
    const mapping = item as Message;
    const hostPort = Number(mapping["host_port"] ?? 0);
    const sandboxPort = Number(mapping["sandbox_port"] ?? 0);
    if (hostPort <= 0 || hostPort > 65535 || sandboxPort <= 0 || sandboxPort > 65535) {
      throw new RoseError(`端口映射 ${hostPort}:${sandboxPort} 超出 1 到 65535`);
    }
    const type = Number(mapping["port_mapping_type"] ?? 0);
    if (type !== 1 && type !== 2) {
      throw new RoseError(`端口映射类型 ${type} 不支持`);
    }
    ports.push(
      `127.0.0.1:${hostPort}:${sandboxPort}/${type === 1 ? "tcp" : "udp"}`,
    );
  }
  if (ports.length > 0) {
    annotations[PORTS_ANNOTATION] = ports.join(",");
  }
  spec["annotations"] = annotations;
}

/** 应用 SandboxOptions：环境变量、挂载与网络；不支持的字段直接报错。 */
export function applySandboxOptions(spec: Json, options: Message): void {
  if (
    nonEmpty(options["stdout_file"]) || nonEmpty(options["stderr_file"]) ||
    options["debug_options"] !== undefined || Number(options["start_timeout_ms"] ?? 0) !== 0
  ) {
    throw new RoseError("不支持 stdout_file、stderr_file、debug_options 或 start_timeout_ms");
  }
  const networking = options["networking_options"];
  if (networking !== undefined) {
    applyNetworkingOptions(spec, networking as Message);
  }

  const env = new Map<string, string>();
  for (const entry of asArray(options["env_vars"])) {
    const item = entry as Message;
    const name = String(item["name"] ?? "");
    if (name === "" || name.includes("=")) {
      throw new RoseError(`无效的环境变量名 "${name}"`);
    }
    if (item["value"] !== undefined) {
      env.set(name, String(item["value"]));
      continue;
    }
    const policy = Number(item["policy"] ?? 0);
    if (policy === 1) {
      const inherited = os.getenv(name);
      if (inherited !== undefined) {
        env.set(name, inherited);
      }
    } else if (policy === 2) {
      env.delete(name);
    } else {
      throw new RoseError(`环境变量 "${name}" 的策略 ${policy} 不支持`);
    }
  }
  const sortedEnv = [...env.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  (spec["process"] as Json)["env"] = sortedEnv.map(([key, value]) => `${key}=${value}`);

  const mounts = spec["mounts"] as Json[];
  for (const entry of asArray(options["mounts"])) {
    const mount = entry as Message;
    const target = cleanPosixPath(String(mount["target"] ?? ""));
    if (!target.startsWith("/") || target === "/") {
      throw new RoseError(`无效的挂载目标 "${mount["target"]}"；根目录用 --rootfs 指定`);
    }
    const item: Json = { destination: target };
    const hostMount = mount["host_mount"] as Message | undefined;
    const tmpfs = mount["sandbox_tmpfs_mount"];
    if (hostMount !== undefined) {
      const source = String(hostMount["host_path"] ?? "");
      if (!source.startsWith("/")) {
        throw new RoseError(`bind 源 "${source}" 不是 Android 绝对路径`);
      }
      item["type"] = "bind";
      item["source"] = source;
      const optionsValue = hostMount["options"] as Message | undefined;
      if (optionsValue === undefined || optionsValue["passthrough"] !== true) {
        item["options"] = ["ro"];
      }
    } else if (tmpfs !== undefined) {
      item["type"] = "tmpfs";
      item["source"] = "tmpfs";
    } else {
      throw new RoseError(`挂载 "${target}" 缺少 host_mount 或 sandbox_tmpfs_mount`);
    }
    mounts.push(item);
  }
}

function asArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function nonEmpty(value: unknown): boolean {
  return typeof value === "string" && value !== "";
}
