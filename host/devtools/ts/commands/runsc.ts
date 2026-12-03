import fs from "node:fs";
import process from "node:process";
import type { Start } from "../../build/generated/proto/rosetta/runsc/runsc";
import { FlagSet, HelpSignal } from "../flags";
import { DevToolsError, UsageError, errBytes, messageOf, out, outBytes, outLine } from "../io";
import { startMetricServer } from "../metrics";
import { EdgeSession } from "../session";
import { parseNetworkMode } from "../spec";
import {
  parseMetricExport,
  parseMetricServer,
  parsePlatforms,
  parseProfile,
  parseSyscalls,
  parseTrace,
} from "./runsc_inspect";
import {
  parseCgroupControl,
  parseCheckpoint,
  parseControl,
  parseCpuFeatures,
  parseCreate,
  parseDebug,
  parseEvents,
  parseExec,
  parseFeatures,
  parseKill,
  parseList,
  parsePs,
  parseRead,
  parseRestore,
  parseRun,
  parseUpdate,
  parseUsage,
} from "./runsc_lifecycle";
import { parsePortForward, runPortForward } from "./runsc_port_forward";
import { parseDo, parseSandboxExec, parseSpec, parseStatefile } from "./runsc_spec";
import { helpAware, type ParseContext, type ParsedCommand } from "./runsc_types";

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

/** 仅解析 runsc 命令行而不连接设备（供入口和宿主单元测试复用）。 */
export function parseRunscArgs(args: readonly string[], serial: string): ParsedCommand {
  const root = new FlagSet("runsc", ROOT_USAGE);
  root.bool("version", false, "显示本机 runsc 的源码版本和 OCI 规范版本");
  let network = "";
  root.func(
    "network",
    "新容器的网络：sandbox 经 NAT 网关出网，none 只有回环；缺省按 OCI annotation，没有时为 sandbox",
    (value) => {
      parseNetworkMode(value);
      network = value;
    },
  );

  let rest: string[];
  try {
    rest = root.parse(args);
  } catch (error) {
    if (error instanceof HelpSignal) {
      return { local: () => out(root.usageText()) };
    }
    throw error;
  }

  if (root.getBool("version")) {
    return {
      local: () => {
        outLine(`runsc version rosetta ${__DEVTOOLS_REVISION__}`);
        outLine(`spec: ${OCI_SPEC_VERSION}`);
      },
    };
  }
  if (rest.length === 0) {
    throw new UsageError("runsc: 缺子命令；使用 runsc --help 查看用法");
  }

  let name = rest[0]!;
  let sub = rest.slice(1);
  if (name === "help") {
    if (sub[0] === "platforms") {
      return parsePlatforms(sub.slice(1));
    }
    if (sub[0] === "syscalls") {
      return parseSyscalls(sub.slice(1));
    }
    if (sub.length > 1) {
      throw new UsageError(`runsc help: 至多指定一个命令，收到 [${sub.join(" ")}]`);
    }
    if (sub.length === 0) {
      return { local: () => out(root.usageText()) };
    }
    name = sub[0]!;
    sub = ["--help"];
  }

  const ctx: ParseContext = { network, serial };
  return parseSubcommand(name, sub, root, ctx);
}

/** runsc 入口：解析参数、执行本地动作或跑一次 Attach 会话。 */
export async function runRunsc(
  args: readonly string[],
  serial: string,
  signal: AbortSignal,
): Promise<number> {
  const parsed = parseRunscArgs(args, serial);
  if (parsed.local !== undefined) {
    parsed.local();
    return 0;
  }
  if (parsed.metricServer !== undefined) {
    return startMetricServer(parsed.metricServer, serial, signal);
  }
  if (parsed.portForward !== undefined) {
    return runPortForward(parsed.start!, parsed.portForward, serial, signal);
  }
  if (parsed.stdoutPath !== undefined) {
    return runSessionToFile(parsed.start!, serial, parsed.stdoutPath, signal, parsed.retainedId);
  }
  const code = await runSession(parsed.start!, serial, signal);
  if (code === 0 && parsed.retainedId !== undefined && parsed.retainedId !== "") {
    outLine(parsed.retainedId);
  }
  return code;
}

function parseSubcommand(
  name: string,
  args: readonly string[],
  globalFlags: FlagSet,
  ctx: ParseContext,
): ParsedCommand {
  switch (name) {
    case "flags":
      return parseFlagsCommand(args, globalFlags);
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

function parseFlagsCommand(args: readonly string[], globalFlags: FlagSet): ParsedCommand {
  const flags = new FlagSet("runsc flags", "runsc flags\n列出本机 runsc 的全局选项。");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError(`runsc flags: 不接受位置参数，收到 [${pos.join(" ")}]`);
  }
  return { local: () => out(globalFlags.optionsText()) };
}

async function runSession(start: Start, serial: string, signal: AbortSignal): Promise<number> {
  const session = new EdgeSession({
    start,
    serial,
    input: process.stdin,
    writeStdout: outBytes,
    writeStderr: errBytes,
  });
  return session.run(signal);
}

/** 提前打开输出文件并流式落盘：文件打不开立刻失败，且大体积 profile 不常驻内存。 */
async function runSessionToFile(
  start: Start,
  serial: string,
  filePath: string,
  signal: AbortSignal,
  retainedId?: string,
): Promise<number> {
  let fd: number;
  try {
    fd = fs.openSync(filePath, "w", 0o644);
  } catch (error) {
    throw new DevToolsError(`runsc: ${messageOf(error)}`);
  }
  try {
    const session = new EdgeSession({
      start,
      serial,
      input: process.stdin,
      writeStdout: (data) => {
        fs.writeSync(fd, data);
      },
      writeStderr: errBytes,
    });
    const code = await session.run(signal);
    if (code === 0 && retainedId !== undefined && retainedId !== "") {
      fs.writeSync(fd, retainedId + "\n");
    }
    return code;
  } finally {
    fs.closeSync(fd);
  }
}
