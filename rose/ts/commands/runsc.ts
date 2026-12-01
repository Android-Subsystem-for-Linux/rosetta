import * as os from "os";
import * as sys from "rose:sys";
import { Device } from "../adb";
import { FlagSet, HelpSignal } from "../flags";
import { RoseError, UsageError, out, outBytes, outLine, decode } from "../io";
import { CancelToken, EdgeSession } from "../session";
import { decode as decodeProto, lookup, type Message } from "../proto";
import parseDuration from "parse-duration";
import { parseTextProto } from "../prototext";
import { startMetricServer } from "../metrics";
import {
  absolutePath,
  applyNetworkToBundleJson,
  applySandboxOptions,
  buildBaseOciSpec,
  mergeNetworkAnnotation,
  parseNetworkMode,
  readBundleConfig,
  writeSpecFile,
  type Json,
} from "../spec";
import { inspectStatefile } from "../statefile";

const OCI_SPEC_VERSION = "1.3.0";

const ROOT_USAGE = `runsc [--network sandbox|none] <命令> [选项] [参数]
runsc --version

命令:
  spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]
  do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]
  sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] <程序> [参数...]
  run [--bundle <目录>] [--detach] <容器 ID>
  create [--bundle <目录>] <容器 ID>
  start <容器 ID>
  exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]
  port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口
  checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>
  restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>
  statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>
  kill [--all] <容器 ID> [信号]
  state | delete | pause | resume | wait <容器 ID>
  ps [--format table|json] <容器 ID>
  usage [--full] <容器 ID>
  events [--stats] [--interval <秒>] <容器 ID>
  read-control <容器 ID> <控制器> <cgroup 路径> <文件名>
  write-control <容器 ID> <控制器> <cgroup 路径> <文件名> <值>
  update --pids-limit <上限> <容器 ID>
  read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>
  debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>
  profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>
  trace <create|delete|list|metadata|stream> [选项] <容器 ID>
  metric-metadata <容器 ID>
  export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 ID>
  metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]
  features
  cpu-features [--bitmask] <容器 ID>
  list [--quiet] [--format text|json]
  help platforms
  help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <容器 ID>
  help [命令]
  flags

全局选项必须放在子命令前，子命令选项必须放在容器 ID 前。
使用 runsc <命令> --help 查看命令帮助。`;

const CONTAINER_ID = /^[\w+.-]+$/;

const LINUX_SIGNALS = [
  "", "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT", "SIGBUS", "SIGFPE",
  "SIGKILL", "SIGUSR1", "SIGSEGV", "SIGUSR2", "SIGPIPE", "SIGALRM", "SIGTERM", "SIGSTKFLT",
  "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP", "SIGTTIN", "SIGTTOU", "SIGURG", "SIGXCPU",
  "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO", "SIGPWR", "SIGSYS",
];

interface Parsed {
  start?: Message;
  local?: () => void;
  retainedId?: string;
  stdoutPath?: string;
  portForward?: { unixPath: string; localPort: number };
  metricServer?: { address: string; prefix: string };
}

/** runsc 入口：解析参数、执行本地动作或跑一次 Attach 会话。 */
export async function runRunsc(args: readonly string[], serial: string): Promise<number> {
  const root = new FlagSet("runsc", ROOT_USAGE);
  root.bool("version", false, "显示本机 runsc 的源码版本和 OCI 规范版本");
  root.string("network", "", "新容器的网络：sandbox 经 NAT 网关出网，none 只有回环");
  let rest: string[];
  try {
    rest = root.parse(args);
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(root.usageText());
      return 0;
    }
    throw error;
  }
  const network = root.getString("network");
  if (network !== "") {
    parseNetworkMode(network);
  }
  if (root.getBool("version")) {
    outLine(`runsc version rosetta ${__ROSE_REVISION__}`);
    outLine(`spec: ${OCI_SPEC_VERSION}`);
    return 0;
  }
  if (rest.length === 0) {
    throw new UsageError("runsc: 缺子命令；使用 runsc --help 查看用法");
  }
  let name = rest[0]!;
  let sub = rest.slice(1);
  if (name === "help") {
    if (sub[0] === "platforms") {
      return runSession({ start: { list_platforms: {} } }, serial, {});
    }
    if (sub[0] === "syscalls") {
      return parseSyscalls(sub.slice(1), serial);
    }
    if (sub.length > 1) {
      throw new UsageError(`runsc help: 至多指定一个命令，收到 [${sub.join(" ")}]`);
    }
    if (sub.length === 0) {
      out(root.usageText());
      return 0;
    }
    name = sub[0]!;
    sub = ["--help"];
  }
  const ctx: ParseContext = { network, serial };
  const parsed = parseCommand(name, sub, ctx);
  if (parsed.local !== undefined) {
    parsed.local();
    return 0;
  }
  if (parsed.metricServer !== undefined) {
    return startMetricServer(parsed.metricServer, serial);
  }
  if (parsed.portForward !== undefined) {
    return runPortForward(parsed.start!, parsed.portForward, serial);
  }
  if (parsed.stdoutPath !== undefined) {
    return runSessionToFile(parsed.start!, serial, parsed.stdoutPath, parsed.retainedId);
  }
  const code = await runSession(parsed.start!, serial, { retainedId: parsed.retainedId });
  return code;
}

interface ParseContext {
  network: string;
  serial: string;
}

function parseCommand(name: string, args: string[], ctx: ParseContext): Parsed {
  switch (name) {
    case "flags":
      return parseFlagsCommand(args);
    case "spec":
      return parseSpec(args);
    case "do":
      return parseDo(args, ctx);
    case "sandboxexec":
      return parseSandboxExec(args, ctx);
    case "statefile":
      return parseStatefile(args);
    case "run":
      return parseRun(args, ctx);
    case "create":
      return parseCreate(args, ctx);
    case "checkpoint":
      return parseCheckpoint(args);
    case "restore":
      return parseRestore(args, ctx);
    case "exec":
      return parseExec(args);
    case "port-forward":
      return parsePortForward(args);
    case "kill":
      return parseKill(args);
    case "ps":
      return parsePs(args);
    case "usage":
      return parseUsage(args);
    case "events":
      return parseEvents(args);
    case "features":
      return parseFeatures(args);
    case "cpu-features":
      return parseCpuFeatures(args);
    case "update":
      return parseUpdate(args);
    case "read":
      return parseRead(args);
    case "debug":
      return parseDebug(args);
    case "profile":
      return parseProfile(args);
    case "trace":
      return parseTrace(args);
    case "export-metrics":
      return parseMetricExport(args);
    case "metric-server":
      return parseMetricServer(args);
    case "read-control":
    case "write-control":
      return parseCgroupControl(name, args);
    case "list":
      return parseList(args);
    case "start":
    case "state":
    case "delete":
    case "pause":
    case "resume":
    case "wait":
    case "metric-metadata":
      return parseControl(name, args);
    default:
      throw new UsageError(`runsc: 未知子命令 "${name}"`);
  }
}

function helpAware<T>(flags: FlagSet, action: () => T): T {
  try {
    return action();
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(flags.usageText());
      return undefined as T;
    }
    throw error;
  }
}

function requireContainerId(cmd: string, pos: string[]): string {
  if (pos.length !== 1 || pos[0] === "") {
    throw new UsageError(`runsc ${cmd}: 需要一个容器 ID，收到 [${pos.join(" ")}]`);
  }
  return pos[0]!;
}

function readBundle(cmd: string, bundle: string, pos: string[], network: string): Message {
  const id = requireContainerId(cmd, pos);
  if (!CONTAINER_ID.test(id)) {
    throw new UsageError(`runsc ${cmd}: 容器 ID "${id}" 只能由字母、数字和 _+.- 组成`);
  }
  const bundleDir = absolutePath(bundle);
  const config = readBundleConfig(bundleDir);
  const spec = network === "" ? config.text : applyNetworkToBundleJson(config.text, network);
  return { container_id: id, spec_json: spec, bundle_path: bundleDir };
}

function buildRunFromSpec(
  name: string,
  spec: Json,
  network: string,
  detach: boolean,
): { start: Message; retainedId: string } {
  if (network !== "") {
    const annotations = (spec["annotations"] as Record<string, string> | undefined) ?? {};
    spec["annotations"] = mergeNetworkAnnotation(annotations, network);
  }
  const id = `${name}-${sys.randomHex(8)}`;
  const run: Message = {
    container: { container_id: id, spec_json: JSON.stringify(spec) },
    detach,
  };
  return { start: { run }, retainedId: detach ? id : "" };
}

function parseFlagsCommand(args: string[]): Parsed {
  const flags = new FlagSet("runsc flags", "runsc flags\n列出本机 runsc 的全局选项。");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError("runsc flags: 不接受位置参数");
  }
  return { local: () => out(globalFlagsText()) };
}

function globalFlagsText(): string {
  return [
    "用法: runsc [--network sandbox|none] <命令> [选项] [参数]",
    "",
    "  -network <值>",
    "    \t新容器的网络：sandbox 经 NAT 网关出网，none 只有回环",
    "  -version",
    "    \t显示本机 runsc 的源码版本和 OCI 规范版本",
    "",
  ].join("\n");
}

function parseSpec(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc spec",
    "runsc [全局选项] spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]",
  );
  flags.string("bundle", ".", "Mac 上写入 config.json 的现有`目录`；不覆盖已有文件");
  flags.string("rootfs", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.string("cwd", "/", "guest 进程的绝对工作`目录`");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const rootfs = flags.getString("rootfs");
  const cwd = flags.getString("cwd");
  const argv = pos.length === 0 ? ["sh"] : pos;
  validateProcessPaths("runsc spec", rootfs, cwd, argv);
  const spec = buildBaseOciSpec(rootfs, cwd, argv);
  return { local: () => writeSpecFile(flags.getString("bundle"), spec) };
}

function validateProcessPaths(cmd: string, rootfs: string, cwd: string, argv: string[]): void {
  if (!rootfs.startsWith("/") || !cwd.startsWith("/")) {
    throw new UsageError(
      `${cmd}: rootfs 和 cwd 必须是绝对路径，rootfs="${rootfs}" cwd="${cwd}"`,
    );
  }
  if (argv.length === 0 || argv[0] === "") {
    throw new UsageError(`${cmd}: 缺少程序名`);
  }
}

function parseDo(args: string[], ctx: ParseContext): Parsed {
  const flags = new FlagSet(
    "runsc do",
    "runsc [全局选项] do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]",
  );
  flags.string("root", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.string("cwd", "/", "guest 进程的绝对工作`目录`");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const root = flags.getString("root");
  const cwd = flags.getString("cwd");
  validateProcessPaths("runsc do", root, cwd, pos);
  const spec = buildBaseOciSpec(root, cwd, pos);
  return buildRunFromSpec("do", spec, ctx.network, false);
}

function parseSandboxExec(args: string[], ctx: ParseContext): Parsed {
  const flags = new FlagSet(
    "runsc sandboxexec",
    "runsc sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] <程序> [参数...]",
  );
  flags.string("rootfs", "", "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.string("cwd", "/", "guest 进程的绝对工作`目录`");
  flags.string("options", "", "Mac 上的 SandboxOptions `文件`，支持 textproto 或二进制 Protobuf");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const rootfs = flags.getString("rootfs");
  const cwd = flags.getString("cwd");
  validateProcessPaths("runsc sandboxexec", rootfs, cwd, pos);
  if (!pos[0]!.startsWith("/")) {
    throw new UsageError(`runsc sandboxexec: 程序须为 guest 绝对路径，收到 "${pos[0]}"`);
  }
  const optionsPath = flags.getString("options");
  if (optionsPath === "") {
    throw new UsageError("runsc sandboxexec: 需要 --options");
  }
  const options = readSandboxOptions(optionsPath);
  const spec = buildBaseOciSpec(rootfs, cwd, pos);
  try {
    applySandboxOptions(spec, options);
  } catch (error) {
    throw new UsageError(`runsc sandboxexec: ${error instanceof Error ? error.message : error}`);
  }
  return buildRunFromSpec("sandboxexec", spec, ctx.network, true);
}

function readSandboxOptions(path: string): Message {
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(sys.readFile(path));
  } catch {
    throw new UsageError(`runsc sandboxexec: open "${path}" failed`);
  }
  try {
    return parseTextProto(lookup("cloud_gvisor_sandboxexec.SandboxOptions"), decode(bytes));
  } catch {
    // 不是合法 textproto 时按二进制 Protobuf 处理。
  }
  try {
    return decodeProto("cloud_gvisor_sandboxexec.SandboxOptions", bytes);
  } catch {
    throw new UsageError(
      `runsc sandboxexec: 解析 "${path}": neither valid textproto nor binary proto`,
    );
  }
}

function parseStatefile(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc statefile",
    "runsc statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>",
  );
  flags.bool("list", false, "列出镜像头中的元数据键（默认行为）");
  flags.string("get", "", "读取镜像头中的一个元数据`键`");
  flags.string("key", "", "镜像完整性校验`密钥`");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 1 || pos[0] === "") {
    throw new UsageError("runsc statefile: 需要一个 Mac 镜像文件");
  }
  const list = flags.getBool("list");
  const getKey = flags.getString("get");
  if (list && getKey !== "") {
    throw new UsageError("runsc statefile: --list 与 --get 只能指定一项");
  }
  const path = pos[0]!;
  const key = flags.getString("key");
  return {
    local: () => {
      try {
        inspectStatefile(path, key, getKey);
      } catch (error) {
        throw new RoseError(
          `runsc statefile "${path}": ${error instanceof Error ? error.message : error}`,
        );
      }
    },
  };
}

function parseRun(args: string[], ctx: ParseContext): Parsed {
  const flags = new FlagSet(
    "runsc run",
    "runsc [全局选项] run [--bundle <目录>] [--detach] <容器 ID>",
  );
  flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`");
  flags.bool("detach", false, "启动后立即返回并保留容器；stdin EOF，输出由 Android 丢弃");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const container = readBundle("run", flags.getString("bundle"), pos, ctx.network);
  const detach = flags.getBool("detach");
  return {
    start: { run: { container, detach } },
    retainedId: detach ? String(container["container_id"]) : "",
  };
}

function parseCreate(args: string[], ctx: ParseContext): Parsed {
  const flags = new FlagSet(
    "runsc create",
    "runsc [全局选项] create [--bundle <目录>] <容器 ID>",
  );
  flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const container = readBundle("create", flags.getString("bundle"), pos, ctx.network);
  return { start: { create: container } };
}

function parseCheckpoint(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc checkpoint",
    "runsc [全局选项] checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>",
  );
  flags.string("image-path", "", "Android 上保存 checkpoint 镜像的绝对路径`目录`");
  flags.bool("leave-running", false, "保存后容器继续运行；缺省时容器随后退出");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("checkpoint", pos);
  const imagePath = flags.getString("image-path");
  if (imagePath === "") {
    throw new UsageError("runsc checkpoint: 缺 --image-path");
  }
  return {
    start: {
      checkpoint: { container_id: id, image_path: imagePath, leave_running: flags.getBool("leave-running") },
    },
  };
}

function parseRestore(args: string[], ctx: ParseContext): Parsed {
  const flags = new FlagSet(
    "runsc restore",
    "runsc [全局选项] restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>",
  );
  flags.string("bundle", ".", "Mac 上包含 config.json 的 bundle `目录`");
  flags.string("image-path", "", "Android 上保存 checkpoint 镜像的绝对路径`目录`");
  flags.bool("detach", false, "恢复后立即返回并保留容器；stdin EOF，输出由 Android 丢弃");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const imagePath = flags.getString("image-path");
  if (imagePath === "") {
    throw new UsageError("runsc restore: 缺 --image-path");
  }
  const container = readBundle("restore", flags.getString("bundle"), pos, ctx.network);
  const detach = flags.getBool("detach");
  return {
    start: { restore: { container, image_path: imagePath, detach } },
    retainedId: detach ? String(container["container_id"]) : "",
  };
}

function parseExec(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc exec",
    "runsc [全局选项] exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]",
  );
  flags.string("cwd", "", "覆盖 guest 工作目录（绝对路径）");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const envs = collectEnvs(args);
  if (pos.length === 0 || pos[0] === "") {
    throw new UsageError("runsc exec: 缺容器 ID");
  }
  const id = pos[0]!;
  let index = 1;
  if (pos[index] === "--") {
    index += 1;
  }
  if (index >= pos.length) {
    throw new UsageError(`runsc exec: 容器 "${id}" 缺命令`);
  }
  const cwd = flags.getString("cwd");
  if (cwd !== "" && !cwd.startsWith("/")) {
    throw new UsageError(`guest 工作目录 "${cwd}" 不是绝对路径`);
  }
  const overrides: Message = { argv: pos.slice(index) };
  if (cwd !== "") {
    overrides["cwd"] = cwd;
  }
  if (envs.length > 0) {
    overrides["env"] = envs;
  }
  return { start: { exec: { container_id: id, request: { overrides } } } };
}

// --env 可重复：FlagSet 只保留最后一次，这里按原始 argv 重新收集。
function collectEnvs(args: readonly string[]): string[] {
  const envs: string[] = [];
  for (let i = 0; i < args.length; i += 1) {
    const token = args[i]!;
    if (token === "--") {
      break;
    }
    if (token === "-env" || token === "--env") {
      const value = args[i + 1];
      if (value !== undefined) {
        validateEnv(value);
        envs.push(value);
        i += 1;
      }
      continue;
    }
    if (token.startsWith("-env=") || token.startsWith("--env=")) {
      const value = token.slice(token.indexOf("=") + 1);
      validateEnv(value);
      envs.push(value);
    }
  }
  return envs;
}

function validateEnv(entry: string): void {
  const equals = entry.indexOf("=");
  if (equals <= 0) {
    throw new UsageError("环境变量应为名称=值");
  }
}

function parseKill(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc kill",
    "runsc [全局选项] kill [--all] <容器 ID> [信号，默认 TERM]",
  );
  flags.bool("all", false, "向容器内全部进程发送信号");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length === 0 || pos.length > 2 || pos[0] === "") {
    throw new UsageError("runsc kill: 需要容器 ID 和可选信号");
  }
  const signal = pos.length === 2 ? parseSignal(pos[1]!) : 15;
  return { start: { kill: { container_id: pos[0], all: flags.getBool("all"), signal } } };
}

function parseSignal(value: string): number {
  const numeric = Number(value);
  if (Number.isInteger(numeric) && numeric > 0 && numeric < 65 && String(numeric) === value) {
    return numeric;
  }
  const name = value.toUpperCase().startsWith("SIG") ? value.toUpperCase() : `SIG${value.toUpperCase()}`;
  const index = LINUX_SIGNALS.indexOf(name);
  if (index > 0) {
    return index;
  }
  throw new UsageError(`runsc kill: 非法信号 "${value}"`);
}

function parsePs(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc ps",
    "runsc [全局选项] ps [--format table|json] <容器 ID>",
  );
  flags.string("format", "table", "输出格式: table 或 json(PID 数组)");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("ps", pos);
  const format = flags.getString("format");
  if (format !== "table" && format !== "json") {
    throw new UsageError(`runsc ps: 不支持的格式 "${format}"`);
  }
  return { start: { ps: { container_id: id, format: format === "table" ? 1 : 2 } } };
}

function parseUsage(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc usage",
    "runsc [全局选项] usage [--full] <容器 ID>",
  );
  flags.bool("full", false, "按类别采集详细的内存用量");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  return {
    start: { memory_usage: { container_id: requireContainerId("usage", pos), full: flags.getBool("full") } },
  };
}

function parseEvents(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc events",
    "runsc [全局选项] events [--stats] [--interval <秒>] <容器 ID>",
  );
  flags.bool("stats", false, "采集一次统计后退出");
  flags.int("interval", 5, "持续输出时的采集间隔，单位秒");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("events", pos);
  const interval = Number(flags.getString("interval"));
  if (!Number.isInteger(interval) || interval <= 0 || interval > 2147483647) {
    throw new UsageError(`runsc events: 非法采集间隔 ${flags.getString("interval")} 秒`);
  }
  return {
    start: {
      events: { container_id: id, stats: flags.getBool("stats"), interval_seconds: interval },
    },
  };
}

function parseFeatures(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc features",
    "runsc [全局选项] features\n输出 Android 运行时的 OCI 能力 JSON。",
  );
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError("runsc features: 不接受位置参数");
  }
  return { start: { features: {} } };
}

function parseCpuFeatures(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc cpu-features",
    "runsc [全局选项] cpu-features [--bitmask] <容器 ID>",
  );
  flags.bool("bitmask", false, "输出逗号分隔的十六进制 uint32 位图");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  return {
    start: {
      cpu_features: { container_id: requireContainerId("cpu-features", pos), bitmask: flags.getBool("bitmask") },
    },
  };
}

function parseUpdate(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc update",
    "runsc [全局选项] update --pids-limit <上限> <容器 ID>",
  );
  flags.int("pids-limit", 0, "guest cgroup v2 子组的进程与线程总数上限（正整数）");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("update", pos);
  const limit = Number(flags.getString("pids-limit"));
  if (!Number.isInteger(limit) || limit <= 0) {
    throw new UsageError(`runsc update: --pids-limit 须为正整数，收到 ${flags.getString("pids-limit")}`);
  }
  return { start: { update_pids_limit: { container_id: id, limit } } };
}

function parseRead(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc read",
    "runsc [全局选项] read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>",
  );
  flags.int("offset", 0, "从文件的此字节偏移开始");
  flags.int("size", 0, "最多读取的字节数，0 表示读到 EOF");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 2 || pos[0] === "" || !pos[1]!.startsWith("/")) {
    throw new UsageError("runsc read: 需要容器 ID 和 guest 绝对路径");
  }
  const offset = Number(flags.getString("offset"));
  const size = Number(flags.getString("size"));
  if (!Number.isInteger(offset) || !Number.isInteger(size) || offset < 0 || size < 0) {
    throw new UsageError(
      `runsc read: 偏移和长度须为非负整数，收到 ${flags.getString("offset")}、${flags.getString("size")}`,
    );
  }
  return { start: { read_file: { container_id: pos[0], path: pos[1], offset, size } } };
}

function parseDebug(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc debug",
    "runsc [全局选项] debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>",
  );
  flags.bool("stacks", false, "输出 Sentry 的 Go goroutine 栈");
  flags.bool("ps", false, "输出 guest 进程表");
  flags.string("log-level", "", "设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("debug", pos);
  const stacks = flags.getBool("stacks");
  const ps = flags.getBool("ps");
  const rawLevel = flags.getString("log-level");
  let level: number | undefined;
  if (rawLevel !== "") {
    const lower = rawLevel.toLowerCase();
    if (lower === "warning" || lower === "0") {
      level = 0;
    } else if (lower === "info" || lower === "1") {
      level = 1;
    } else if (lower === "debug" || lower === "2") {
      level = 2;
    } else {
      throw new UsageError(`不支持的日志级别 "${rawLevel}"`);
    }
  }
  if (!stacks && !ps && level === undefined) {
    throw new UsageError("runsc debug: 请指定 --stacks、--ps 或 --log-level");
  }
  const debug: Message = { container_id: id, stacks, ps };
  if (level !== undefined) {
    debug["log_level"] = level;
  }
  return { start: { debug } };
}

const PROFILE_KINDS: Record<string, number> = {
  CPU: 1,
  HEAP: 2,
  GOROUTINE: 3,
  BLOCK: 4,
  MUTEX: 5,
  TRACE: 6,
};

function parseProfile(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc profile",
    "runsc [全局选项] profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>",
  );
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length === 0) {
    throw new UsageError("runsc profile: 缺少采集类型");
  }
  const kindName = pos[0]!;
  const kind = PROFILE_KINDS[kindName.toUpperCase()];
  if (kind === undefined) {
    throw new UsageError(`runsc profile: 未知采集类型 "${kindName}"`);
  }
  const sub = new FlagSet(`runsc profile ${kindName}`, `runsc profile ${kindName} [选项] <容器 ID>`);
  sub.string("output", "", "写入 Mac 上的`文件`，默认写 stdout");
  let hasDuration = false;
  let defaultNanos = 0;
  if (kind === 2) {
    sub.string("delay", "", "采集前的等待时长");
  } else if (kind !== 3) {
    hasDuration = true;
    defaultNanos = 30_000_000_000;
    sub.int("duration", 30, "采集时长，例如 5s");
  }
  const subPos = helpAware(sub, () => sub.parse(pos.slice(1)));
  if (subPos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId(`profile ${kindName}`, subPos);
  let nanos = defaultNanos;
  if (hasDuration) {
    const raw = sub.getString("duration");
    nanos = parseDurationNanos(raw);
    if (nanos <= 0) {
      throw new UsageError(`runsc profile ${kindName}: 非法时长 ${raw}`);
    }
  } else if (kind === 2) {
    const raw = sub.getString("delay");
    if (raw !== "") {
      nanos = parseDurationNanos(raw);
    }
  }
  return {
    start: { profile: { container_id: id, request: { kind, duration_nanos: nanos } } },
    stdoutPath: sub.getString("output"),
  };
}

/** parse-duration 返回毫秒；协议里用纳秒。纯数字沿用 Go 的纳秒语义。 */
function parseDurationNanos(raw: string): number {
  if (/^\d+$/.test(raw)) {
    return Number(raw);
  }
  const millis = parseDuration(raw);
  if (millis === null || millis === undefined || Number.isNaN(millis)) {
    throw new UsageError(`invalid duration "${raw}"`);
  }
  return Math.round(millis * 1e6);
}

function parseTrace(args: string[]): Parsed {
  const op = args[0];
  const usage = "runsc [全局选项] trace <create|delete|list|metadata|stream> [选项] <容器 ID>";
  if (op === undefined) {
    throw new UsageError("runsc trace: 缺子命令，使用 runsc trace --help");
  }
  if (op === "--help" || op === "-h" || op === "-help") {
    out(new FlagSet("runsc trace", usage).usageText());
    return { local: () => {} };
  }
  const flags = new FlagSet(`runsc trace ${op}`, usage);
  if (op === "create") {
    flags.string("config", "", "Mac 上的 trace 会话 JSON `文件`");
    flags.bool("force", false, "替换同名 trace 会话");
  } else if (op === "delete") {
    flags.string("name", "", "要删除的 trace 会话`名称`");
  }
  const pos = helpAware(flags, () => flags.parse(args.slice(1)));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 1 || pos[0] === "") {
    throw new UsageError(`runsc trace ${op}: 需要一个容器 ID`);
  }
  const id = pos[0]!;
  if (op === "create") {
    const configPath = flags.getString("config");
    if (configPath === "") {
      throw new UsageError("runsc trace create: 需要 --config");
    }
    let text: string;
    try {
      text = decode(new Uint8Array(sys.readFile(configPath)));
    } catch {
      throw new UsageError(`runsc trace create: open "${configPath}" failed`);
    }
    let session: Message;
    try {
      session = lookup("rosetta.hosted.TraceSessionConfig").fromJson(JSON.parse(text)) as unknown as Message;
    } catch (error) {
      throw new UsageError(
        `runsc trace create: 解析 "${configPath}": ${error instanceof Error ? error.message : error}`,
      );
    }
    return {
      start: {
        trace: { container_id: id, create: { session, force: flags.getBool("force") } },
      },
    };
  }
  if (op === "delete") {
    const name = flags.getString("name");
    if (name === "") {
      throw new UsageError("runsc trace delete: 需要 --name");
    }
    return { start: { trace: { container_id: id, delete_name: name } } };
  }
  if (op === "list" || op === "metadata" || op === "stream") {
    return { start: { trace: { container_id: id, [op]: {} } } };
  }
  throw new UsageError(`runsc trace: 未知子命令 "${op}"`);
}

function parseMetricExport(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc export-metrics",
    "runsc export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 ID>",
  );
  flags.string("exporter-prefix", "runsc_", "Prometheus 指标名前缀");
  flags.string("sandbox-metrics-filter", "", "按加前缀前的指标名匹配`正则表达式`");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  return {
    start: {
      export_metrics: {
        container_id: requireContainerId("export-metrics", pos),
        prefix: flags.getString("exporter-prefix"),
        filter: flags.getString("sandbox-metrics-filter"),
      },
    },
  };
}

function parseMetricServer(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc metric-server",
    "runsc [全局选项] metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]",
  );
  flags.string("listen", "", "Mac 回环监听`地址`，端口 0 由系统分配");
  flags.string("exporter-prefix", "", "Prometheus 指标名前缀");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError("runsc metric-server: 不接受位置参数");
  }
  return {
    metricServer: { address: flags.getString("listen"), prefix: flags.getString("exporter-prefix") },
  };
}

function parseCgroupControl(name: string, args: string[]): Parsed {
  const expected = name === "write-control" ? 5 : 4;
  const usage = `runsc [全局选项] ${name} <容器 ID> <控制器> <cgroup 路径> <文件名>${name === "write-control" ? " <值>" : ""}`;
  const flags = new FlagSet(`runsc ${name}`, usage);
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== expected || pos[0] === "") {
    throw new UsageError(`runsc ${name}: 需要 ${expected} 个位置参数和非空容器 ID`);
  }
  const ref = {
    container_id: pos[0],
    controller: pos[1],
    path: pos[2],
    name: pos[3],
  };
  if (name === "read-control") {
    return { start: { read_control: ref } };
  }
  return { start: { write_control: { file: ref, value: pos[4] } } };
}

function parseList(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc list",
    "runsc [全局选项] list [--quiet] [--format text|json]",
  );
  flags.bool("quiet", false, "只输出容器 ID，每行一个");
  flags.string("format", "text", "输出格式: text 或 json");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError("runsc list: 不接受位置参数");
  }
  const format = flags.getString("format");
  let code = 0;
  if (format === "text") {
    code = 1;
  } else if (format === "json") {
    code = 2;
  } else {
    throw new UsageError(`runsc list: 不支持的格式 "${format}"`);
  }
  if (flags.getBool("quiet")) {
    code = 3;
  }
  return { start: { list_containers: { format: code } } };
}

function parseControl(name: string, args: string[]): Parsed {
  let usage = `runsc [全局选项] ${name} <容器 ID>`;
  if (name === "start") {
    usage += "\n启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃，容器由 delete 删除。";
  }
  const flags = new FlagSet(`runsc ${name}`, usage);
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId(name, pos);
  const ref = { container_id: id };
  switch (name) {
    case "start":
      return { start: { start_container: ref } };
    case "state":
      return { start: { state: ref } };
    case "delete":
      return { start: { delete: ref } };
    case "pause":
      return { start: { pause: ref } };
    case "resume":
      return { start: { resume: ref } };
    case "wait":
      return { start: { wait: ref } };
    default:
      return { start: { metric_metadata: ref } };
  }
}

async function parseSyscalls(args: string[], serial: string): Promise<number> {
  const flags = new FlagSet(
    "runsc help syscalls",
    "runsc help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <容器 ID>",
  );
  flags.string("os", "all", "筛选操作系统，例如 linux");
  flags.string("arch", "all", "筛选架构，例如 arm64");
  flags.string("format", "table", "输出格式：table、csv 或 json");
  flags.string("filename", "", "写入 Mac 上的`文件`，默认写 stdout");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return 0;
  }
  const id = requireContainerId("help syscalls", pos);
  const format = flags.getString("format").toUpperCase();
  const code = format === "TABLE" ? 1 : format === "CSV" ? 2 : format === "JSON" ? 3 : 0;
  if (code === 0) {
    throw new UsageError(`runsc help syscalls: 不支持的格式 "${flags.getString("format")}"`);
  }
  const start = {
    syscalls: {
      container_id: id,
      os: flags.getString("os"),
      arch: flags.getString("arch"),
      format: code,
    },
  };
  const filename = flags.getString("filename");
  if (filename !== "") {
    return runSessionToFile(start, serial, filename);
  }
  return runSession(start, serial, {});
}

export interface SessionOptions {
  retainedId?: string;
}

function sessionFor(
  start: Message,
  serial: string,
  writeStdout: (data: Uint8Array) => void,
  writeStderr: (data: Uint8Array) => void,
  closeStdout?: () => boolean,
): EdgeSession {
  return new EdgeSession({
    start,
    serial,
    stdinFd: 0,
    writeStdout,
    writeStderr,
    closeStdout,
  });
}

export function runSessionWith(
  start: Message,
  serial: string,
  writeStdout: (data: Uint8Array) => void,
  writeStderr: (data: Uint8Array) => void,
  closeStdout?: () => boolean,
): Promise<number> {
  const session = sessionFor(start, serial, writeStdout, writeStderr, closeStdout);
  return session.run(currentCancel());
}

let cancelToken = new CancelToken();

export function currentCancel(): CancelToken {
  return cancelToken;
}

export function installSignalHandlers(): void {
  const handler = (): void => {
    cancelToken.cancel();
  };
  os.signal(2, handler);
  os.signal(15, handler);
}

async function runSession(
  start: Message,
  serial: string,
  options: SessionOptions,
): Promise<number> {
  const code = await runSessionWith(start, serial, outBytes, (data) => writeAllStderr(data));
  if (code === 0 && options.retainedId !== undefined && options.retainedId !== "") {
    outLine(options.retainedId);
  }
  return code;
}

async function runSessionToFile(
  start: Message,
  serial: string,
  path: string,
  retainedId?: string,
): Promise<number> {
  let output: number[] = [];
  const code = await runSessionWith(
    start,
    serial,
    (data) => {
      for (const byte of data) {
        output.push(byte);
      }
    },
    (data) => writeAllStderr(data),
  );
  try {
    sys.writeFile(path, Uint8Array.from(output), false);
  } catch (error) {
    throw new RoseError(`runsc: 写入 "${path}": ${error instanceof Error ? error.message : error}`);
  }
  if (code === 0 && retainedId !== undefined && retainedId !== "") {
    outLine(retainedId);
  }
  return code;
}

function writeAllStderr(data: Uint8Array): void {
  let offset = 0;
  while (offset < data.length) {
    const n = sys.write(2, data.subarray(offset));
    if (n > 0) {
      offset += n;
      continue;
    }
    os.sleep(1);
  }
}

async function runPortForward(
  start: Message,
  config: { unixPath: string; localPort: number },
  serial: string,
): Promise<number> {
  const device = new Device(serial);
  await device.resolve();

  if (config.unixPath !== "") {
    const fd = sys.connectUnix(config.unixPath, 10000);
    return relaySocket(start, device.serial, fd);
  }

  const listener = sys.listenTcp("127.0.0.1", config.localPort, 64);
  const pf = start["port_forward"] as Message;
  outLine(`转发 127.0.0.1:${listener.port} 到容器 "${pf["container_id"]}" 的 127.0.0.1:${pf["port"]}`);

  const lifetime = new CancelToken();
  const waitStart = { wait: { container_id: pf["container_id"] } };
  const waitSession = sessionFor(
    waitStart,
    device.serial,
    () => {},
    (data) => writeAllStderr(data),
  );
  const waitPromise = waitSession.run(lifetime).then((code) => {
    lifetime.cancel();
    return code;
  });
  void waitPromise;

  const sockets = new Set<number>();
  os.setReadHandler(listener.fd, () => {
    for (;;) {
      const fd = sys.accept(listener.fd);
      if (fd === null) {
        return;
      }
      sockets.add(fd);
      void relaySocket(start, device.serial, fd, lifetime).finally(() => sockets.delete(fd));
    }
  });
  const waitCode = await waitPromise;
  os.setReadHandler(listener.fd, null);
  sys.close(listener.fd);
  for (const fd of sockets) {
    sys.close(fd);
  }
  return waitCode;
}

async function relaySocket(
  start: Message,
  serial: string,
  fd: number,
  lifetime: CancelToken = new CancelToken(),
): Promise<number> {
  const session = new EdgeSession({
    start,
    serial,
    stdinFd: fd,
    writeStdout: (data) => {
      let offset = 0;
      while (offset < data.length) {
        const n = sys.write(fd, data.subarray(offset));
        if (n > 0) {
          offset += n;
          continue;
        }
        os.sleep(1);
      }
    },
    writeStderr: (data) => writeAllStderr(data),
    closeStdout: () => {
      sys.shutdownWrite(fd);
      return true;
    },
  });
  const code = await session.run(lifetime);
  sys.close(fd);
  return code;
}

function parsePortForward(args: string[]): Parsed {
  const flags = new FlagSet(
    "runsc port-forward",
    "runsc port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口",
  );
  flags.string("stream", "", "连接 Mac 上已有的 Unix socket `路径`，仅转发这一条连接");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 2 || pos[0] === "") {
    throw new UsageError("runsc port-forward: 需要容器 ID 和端口");
  }
  const unixPath = flags.getString("stream");
  const spec = pos[1]!;
  const colon = spec.indexOf(":");
  const hasLocal = colon >= 0;
  if (hasLocal && unixPath !== "") {
    throw new UsageError("runsc port-forward: --stream 只接受 guest 端口");
  }
  const localText = hasLocal ? spec.slice(0, colon) : "";
  const remoteText = hasLocal ? spec.slice(colon + 1) : spec;
  const guest = parsePort(remoteText);
  if (guest === 0) {
    throw new UsageError(`runsc port-forward: 无效的 guest 端口 "${remoteText}"`);
  }
  let localPort = guest;
  if (hasLocal) {
    localPort = parsePort(localText);
    if (localPort < 0) {
      throw new UsageError(`runsc port-forward: 无效的本机端口 "${localText}"`);
    }
  }
  return {
    start: { port_forward: { container_id: pos[0], port: guest } },
    portForward: { unixPath, localPort },
  };
}

function parsePort(text: string): number {
  if (!/^\d+$/.test(text)) {
    return -1;
  }
  const value = Number(text);
  return value >= 0 && value <= 65535 ? value : -1;
}


