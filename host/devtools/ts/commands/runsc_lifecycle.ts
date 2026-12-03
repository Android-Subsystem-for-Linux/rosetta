import path from "node:path";
import { ExecOverrides, ExecRequest } from "../../build/generated/proto/rosetta/hosted/bindings";
import {
  CgroupControlRef,
  CgroupControlWrite,
  Checkpoint,
  ContainerConfig,
  ContainerRef,
  CpuFeaturesRequest,
  Debug,
  Events,
  Exec,
  FeaturesRequest,
  Kill,
  ListContainers,
  ListContainers_Format,
  MemoryUsageRequest,
  Ps,
  Ps_Format,
  ReadFile,
  Restore,
  Run,
  Start,
  UpdatePidsLimit,
} from "../../build/generated/proto/rosetta/runsc/runsc";
import { FlagSet } from "../flags";
import { UsageError, messageOf } from "../io";
import { absolutePath, applyNetworkToBundleJson, readBundleConfig } from "../spec";
import {
  helpAware,
  requireContainerId,
  type ParseContext,
  type ParsedCommand,
} from "./runsc_types";

const CONTAINER_ID = /^[\w+.-]+$/;

// Guest 信号采用 Linux 通用 ABI 编号，不使用宿主 Darwin 编号。
const LINUX_SIGNALS = [
  "",
  "SIGHUP",
  "SIGINT",
  "SIGQUIT",
  "SIGILL",
  "SIGTRAP",
  "SIGABRT",
  "SIGBUS",
  "SIGFPE",
  "SIGKILL",
  "SIGUSR1",
  "SIGSEGV",
  "SIGUSR2",
  "SIGPIPE",
  "SIGALRM",
  "SIGTERM",
  "SIGSTKFLT",
  "SIGCHLD",
  "SIGCONT",
  "SIGSTOP",
  "SIGTSTP",
  "SIGTTIN",
  "SIGTTOU",
  "SIGURG",
  "SIGXCPU",
  "SIGXFSZ",
  "SIGVTALRM",
  "SIGPROF",
  "SIGWINCH",
  "SIGIO",
  "SIGPWR",
  "SIGSYS",
];

function readBundle(
  cmd: string,
  bundle: string,
  pos: readonly string[],
  network: string,
): ContainerConfig {
  const id = requireContainerId(cmd, pos);
  if (!CONTAINER_ID.test(id)) {
    throw new UsageError(`runsc ${cmd}: 容器 ID "${id}" 只能由字母、数字和 _+.- 组成`);
  }
  const bundleDir = absolutePath(bundle);
  try {
    const config = readBundleConfig(bundleDir);
    const specJson = network === "" ? config.text : applyNetworkToBundleJson(config.text, network);
    return ContainerConfig.create({ containerId: id, specJson, bundlePath: bundleDir });
  } catch (error) {
    throw new UsageError(`runsc ${cmd}: ${messageOf(error)}`);
  }
}

export function parseRun(args: readonly string[], ctx: ParseContext): ParsedCommand {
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
  return {
    start: Start.create({
      command: {
        oneofKind: "run",
        run: Run.create({ container, detach: flags.getBool("detach") }),
      },
    }),
  };
}

export function parseCreate(args: readonly string[], ctx: ParseContext): ParsedCommand {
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
  return {
    start: Start.create({ command: { oneofKind: "create", create: container } }),
  };
}

export function parseCheckpoint(args: readonly string[]): ParsedCommand {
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
    start: Start.create({
      command: {
        oneofKind: "checkpoint",
        checkpoint: Checkpoint.create({
          containerId: id,
          imagePath,
          leaveRunning: flags.getBool("leave-running"),
        }),
      },
    }),
  };
}

export function parseRestore(args: readonly string[], ctx: ParseContext): ParsedCommand {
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
  return {
    start: Start.create({
      command: {
        oneofKind: "restore",
        restore: Restore.create({
          container,
          imagePath,
          detach: flags.getBool("detach"),
        }),
      },
    }),
  };
}

export function parseExec(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc exec",
    "runsc [全局选项] exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]",
  );
  let cwd = "";
  flags.func("cwd", "覆盖 guest 工作目录（绝对路径）", (dir) => {
    if (!path.isAbsolute(dir)) {
      throw new Error(`guest 工作目录 "${dir}" 不是绝对路径`);
    }
    cwd = dir;
  });
  flags.variadic("env", "添加或覆盖环境变量`名称=值`，可重复指定");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const envs = flags.getAll("env");
  for (const entry of envs) {
    if (entry.indexOf("=") <= 0) {
      throw new UsageError("runsc exec: 环境变量应为名称=值");
    }
  }
  if (pos.length === 0 || pos[0] === "") {
    throw new UsageError(`runsc exec: 缺容器 ID，收到 [${pos.join(" ")}]`);
  }
  const id = pos[0]!;
  let index = 1;
  if (pos[index] === "--") {
    index += 1;
  }
  if (index >= pos.length) {
    throw new UsageError(`runsc exec: 容器 "${id}" 缺命令`);
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "exec",
        exec: Exec.create({
          containerId: id,
          request: ExecRequest.create({
            process: {
              oneofKind: "overrides",
              overrides: ExecOverrides.create({
                argv: pos.slice(index),
                cwd,
                env: [...envs],
              }),
            },
          }),
        }),
      },
    }),
  };
}

export function parseKill(args: readonly string[]): ParsedCommand {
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
    throw new UsageError(`runsc kill: 需要容器 ID 和可选信号，收到 [${pos.join(" ")}]`);
  }
  const signal = pos.length === 2 ? parseLinuxSignal(pos[1]!) : 15;
  return {
    start: Start.create({
      command: {
        oneofKind: "kill",
        kill: Kill.create({ containerId: pos[0]!, all: flags.getBool("all"), signal }),
      },
    }),
  };
}

function parseLinuxSignal(value: string): number {
  if (/^\d+$/.test(value)) {
    const numeric = Number(value);
    if (Number.isInteger(numeric) && numeric > 0 && numeric < 65) {
      return numeric;
    }
  }
  const upper = value.toUpperCase();
  const name = upper.startsWith("SIG") ? upper : `SIG${upper}`;
  const index = LINUX_SIGNALS.indexOf(name);
  if (index > 0) {
    return index;
  }
  throw new UsageError(`runsc kill: 非法信号 "${value}"`);
}

export function parsePs(args: readonly string[]): ParsedCommand {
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
  const raw = flags.getString("format");
  const format =
    raw === "table" ? Ps_Format.TABLE : raw === "json" ? Ps_Format.JSON : Ps_Format.FORMAT_UNSPECIFIED;
  if (format === Ps_Format.FORMAT_UNSPECIFIED) {
    throw new UsageError(`runsc ps: 不支持的格式 "${raw}"`);
  }
  return {
    start: Start.create({
      command: { oneofKind: "ps", ps: Ps.create({ containerId: id, format }) },
    }),
  };
}

export function parseUsage(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet("runsc usage", "runsc [全局选项] usage [--full] <容器 ID>");
  flags.bool("full", false, "按类别采集详细的内存用量");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "memoryUsage",
        memoryUsage: MemoryUsageRequest.create({
          containerId: requireContainerId("usage", pos),
          full: flags.getBool("full"),
        }),
      },
    }),
  };
}

export function parseEvents(args: readonly string[]): ParsedCommand {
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
  const interval = flags.getInt("interval");
  if (!Number.isInteger(interval) || interval <= 0 || interval > 2147483647) {
    throw new UsageError(`runsc events: 非法采集间隔 ${interval} 秒`);
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "events",
        events: Events.create({
          containerId: id,
          stats: flags.getBool("stats"),
          intervalSeconds: interval,
        }),
      },
    }),
  };
}

export function parseFeatures(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc features",
    "runsc [全局选项] features\n输出 Android 运行时的 OCI 能力 JSON。",
  );
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError(`runsc features: 不接受位置参数，收到 [${pos.join(" ")}]`);
  }
  return {
    start: Start.create({
      command: { oneofKind: "features", features: FeaturesRequest.create() },
    }),
  };
}

export function parseCpuFeatures(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc cpu-features",
    "runsc cpu-features [--bitmask] <容器 ID>",
  );
  flags.bool("bitmask", false, "输出逗号分隔的十六进制 uint32 位图");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "cpuFeatures",
        cpuFeatures: CpuFeaturesRequest.create({
          containerId: requireContainerId("cpu-features", pos),
          bitmask: flags.getBool("bitmask"),
        }),
      },
    }),
  };
}

export function parseUpdate(args: readonly string[]): ParsedCommand {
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
  const limit = flags.getInt("pids-limit");
  if (!Number.isInteger(limit) || limit <= 0) {
    throw new UsageError(`runsc update: --pids-limit 须为正整数，收到 ${limit}`);
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "updatePidsLimit",
        updatePidsLimit: UpdatePidsLimit.create({ containerId: id, limit: BigInt(limit) }),
      },
    }),
  };
}

export function parseRead(args: readonly string[]): ParsedCommand {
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
  if (pos.length !== 2 || pos[0] === "" || !path.isAbsolute(pos[1]!)) {
    throw new UsageError(`runsc read: 需要容器 ID 和 guest 绝对路径，收到 [${pos.join(" ")}]`);
  }
  const offset = flags.getInt("offset");
  const size = flags.getInt("size");
  if (!Number.isInteger(offset) || !Number.isInteger(size) || offset < 0 || size < 0) {
    throw new UsageError(`runsc read: 偏移和长度须为非负整数，收到 ${offset}、${size}`);
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "readFile",
        readFile: ReadFile.create({
          containerId: pos[0]!,
          path: pos[1]!,
          offset: BigInt(offset),
          size: BigInt(size),
        }),
      },
    }),
  };
}

export function parseDebug(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc debug",
    "runsc [全局选项] debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>",
  );
  flags.bool("stacks", false, "输出 Sentry 的 Go goroutine 栈");
  flags.bool("ps", false, "输出 guest 进程表");
  let logLevel: number | undefined;
  flags.func("log-level", "设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)", (raw) => {
    switch (raw.toLowerCase()) {
      case "warning":
      case "0":
        logLevel = 0;
        break;
      case "info":
      case "1":
        logLevel = 1;
        break;
      case "debug":
      case "2":
        logLevel = 2;
        break;
      default:
        throw new Error(`不支持的日志级别 "${raw}"`);
    }
  });
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId("debug", pos);
  const stacks = flags.getBool("stacks");
  const ps = flags.getBool("ps");
  if (!stacks && !ps && logLevel === undefined) {
    throw new UsageError("runsc debug: 请指定 --stacks、--ps 或 --log-level");
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "debug",
        debug: Debug.create({ containerId: id, stacks, ps, logLevel }),
      },
    }),
  };
}

export function parseCgroupControl(
  name: "read-control" | "write-control",
  args: readonly string[],
): ParsedCommand {
  const expected = name === "write-control" ? 5 : 4;
  const usage = `runsc [全局选项] ${name} <容器 ID> <控制器> <cgroup 路径> <文件名>${
    name === "write-control" ? " <值>" : ""
  }`;
  const flags = new FlagSet(`runsc ${name}`, usage);
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== expected || pos[0] === "") {
    throw new UsageError(`runsc ${name}: 需要 ${expected} 个位置参数和非空容器 ID`);
  }
  const ref = CgroupControlRef.create({
    containerId: pos[0]!,
    controller: pos[1]!,
    path: pos[2]!,
    name: pos[3]!,
  });
  if (name === "read-control") {
    return { start: Start.create({ command: { oneofKind: "readControl", readControl: ref } }) };
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "writeControl",
        writeControl: CgroupControlWrite.create({ file: ref, value: pos[4]! }),
      },
    }),
  };
}

export function parseList(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet("runsc list", "runsc [全局选项] list [--quiet] [--format text|json]");
  flags.bool("quiet", false, "只输出容器 ID，每行一个");
  flags.string("format", "text", "输出格式: text 或 json");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError(`runsc list: 不接受位置参数，收到 [${pos.join(" ")}]`);
  }
  const raw = flags.getString("format");
  let format: ListContainers_Format;
  if (raw === "text") {
    format = ListContainers_Format.TEXT;
  } else if (raw === "json") {
    format = ListContainers_Format.JSON;
  } else {
    throw new UsageError(`runsc list: 不支持的格式 "${raw}"`);
  }
  if (flags.getBool("quiet")) {
    format = ListContainers_Format.IDS;
  }
  return {
    start: Start.create({
      command: { oneofKind: "listContainers", listContainers: ListContainers.create({ format }) },
    }),
  };
}

export function parseControl(
  name: "start" | "state" | "delete" | "pause" | "resume" | "wait" | "metric-metadata",
  args: readonly string[],
): ParsedCommand {
  let usage = `runsc [全局选项] ${name} <容器 ID>`;
  if (name === "start") {
    usage += "\n启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃，容器由 delete 删除。";
  }
  const flags = new FlagSet(`runsc ${name}`, usage);
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  const ref = ContainerRef.create({ containerId: requireContainerId(name, pos) });
  switch (name) {
    case "start":
      return { start: Start.create({ command: { oneofKind: "startContainer", startContainer: ref } }) };
    case "state":
      return { start: Start.create({ command: { oneofKind: "state", state: ref } }) };
    case "delete":
      return { start: Start.create({ command: { oneofKind: "delete", delete: ref } }) };
    case "pause":
      return { start: Start.create({ command: { oneofKind: "pause", pause: ref } }) };
    case "resume":
      return { start: Start.create({ command: { oneofKind: "resume", resume: ref } }) };
    case "wait":
      return { start: Start.create({ command: { oneofKind: "wait", wait: ref } }) };
    case "metric-metadata":
      return { start: Start.create({ command: { oneofKind: "metricMetadata", metricMetadata: ref } }) };
  }
}
