import fs from "node:fs";
import parseDuration from "parse-duration";
import { Empty } from "../../build/generated/proto/google/protobuf/empty";
import {
  ProfileRequest,
  ProfileRequest_Kind,
} from "../../build/generated/proto/rosetta/hosted/bindings";
import {
  TraceCreateRequest,
  TraceSessionConfig,
} from "../../build/generated/proto/rosetta/hosted/trace";
import {
  ExportMetrics,
  ListPlatforms,
  Profile,
  Start,
  SyscallsRequest,
  SyscallsRequest_Format,
  Trace,
} from "../../build/generated/proto/rosetta/runsc/runsc";
import { FlagSet } from "../flags";
import { UsageError, messageOf, out } from "../io";
import { validateMetricServerConfig } from "../metrics";
import { helpAware, requireContainerId, type ParsedCommand } from "./runsc_types";

const PROFILE_KINDS: Record<string, ProfileRequest_Kind> = {
  CPU: ProfileRequest_Kind.CPU,
  HEAP: ProfileRequest_Kind.HEAP,
  GOROUTINE: ProfileRequest_Kind.GOROUTINE,
  BLOCK: ProfileRequest_Kind.BLOCK,
  MUTEX: ProfileRequest_Kind.MUTEX,
  TRACE: ProfileRequest_Kind.TRACE,
};

// 与 Go time.ParseDuration 一致：0 允许无单位，其余必须由带单位的时间段组成。
const GO_DURATION_SYNTAX = /^[+-]?(?:0|(?:(?:\d+(?:\.\d+)?|\.\d+)(?:ns|us|µs|μs|ms|s|m|h))+)$/;

/** 严格按 Go time.ParseDuration 口径解析为纳秒（底层计算复用 parse-duration）。 */
export function parseGoDurationNanos(raw: string): bigint {
  if (!GO_DURATION_SYNTAX.test(raw)) {
    throw new UsageError(`invalid duration "${raw}"`);
  }
  if (raw === "0" || raw === "+0" || raw === "-0") {
    return 0n;
  }
  const normalized = raw.startsWith("+") ? raw.slice(1) : raw;
  const ns = parseDuration(normalized, "ns");
  if (ns === null || ns === undefined || Number.isNaN(ns) || !Number.isFinite(ns)) {
    throw new UsageError(`invalid duration "${raw}"`);
  }
  return BigInt(Math.round(ns));
}

export function parseProfile(args: readonly string[]): ParsedCommand {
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

  const timingUsage =
    kind === ProfileRequest_Kind.HEAP
      ? " [--delay <时长>]"
      : kind === ProfileRequest_Kind.GOROUTINE
        ? ""
        : " [--duration <时长>]";
  const sub = new FlagSet(
    `runsc profile ${kindName}`,
    `runsc profile ${kindName}${timingUsage} [--output <文件>] <容器 ID>`,
  );
  let hasDuration = false;
  if (kind === ProfileRequest_Kind.HEAP) {
    sub.string("delay", "0s", "采集前的等待时长");
  } else if (kind !== ProfileRequest_Kind.GOROUTINE) {
    hasDuration = true;
    sub.string("duration", "30s", "采集时长，例如 5s");
  }
  sub.string("output", "", "写入 Mac 上的`文件`，默认写 stdout");
  const subPos = helpAware(sub, () => sub.parse(pos.slice(1)));
  if (subPos === undefined) {
    return { local: () => {} };
  }
  const id = requireContainerId(`profile ${kindName}`, subPos);

  let nanos = 0n;
  if (hasDuration) {
    const raw = sub.getString("duration");
    nanos = parseGoDurationNanos(raw);
    if (nanos <= 0n) {
      throw new UsageError(`runsc profile ${kindName}: 非法时长 ${raw}`);
    }
  } else if (kind === ProfileRequest_Kind.HEAP) {
    const raw = sub.getString("delay");
    nanos = parseGoDurationNanos(raw);
    if (nanos < 0n) {
      throw new UsageError(`runsc profile ${kindName}: 非法时长 ${raw}`);
    }
  }

  const output = sub.getString("output");
  return {
    start: Start.create({
      command: {
        oneofKind: "profile",
        profile: Profile.create({
          containerId: id,
          request: ProfileRequest.create({ kind, durationNanos: nanos }),
        }),
      },
    }),
    stdoutPath: output !== "" ? output : undefined,
  };
}

export function parseTrace(args: readonly string[]): ParsedCommand {
  const usage = "runsc [全局选项] trace <create|delete|list|metadata|stream> [选项] <容器 ID>";
  if (args.length === 0) {
    throw new UsageError("runsc trace: 缺子命令，使用 runsc trace --help");
  }
  const op = args[0]!;
  if (op === "--help" || op === "-h" || op === "-help") {
    out(new FlagSet("runsc trace", usage).usageText());
    return { local: () => {} };
  }
  const rest = args.slice(1);
  if (op === "create") {
    const flags = new FlagSet(
      "runsc trace create",
      "runsc [全局选项] trace create --config <Mac 文件> [--force] <容器 ID>",
    );
    flags.string("config", "", "Mac 上的 trace 会话 JSON `文件`");
    flags.bool("force", false, "替换同名 trace 会话");
    const pos = helpAware(flags, () => flags.parse(rest));
    if (pos === undefined) {
      return { local: () => {} };
    }
    const id = requireContainerId("trace create", pos);
    const configPath = flags.getString("config");
    if (configPath === "") {
      throw new UsageError("runsc trace create: 需要 --config");
    }
    let text: string;
    try {
      text = fs.readFileSync(configPath, "utf8");
    } catch (error) {
      throw new UsageError(`runsc trace create: ${messageOf(error)}`);
    }
    let session: TraceSessionConfig;
    try {
      session = TraceSessionConfig.fromJson(JSON.parse(text));
    } catch (error) {
      throw new UsageError(`runsc trace create: 解析 "${configPath}": ${messageOf(error)}`);
    }
    return {
      start: Start.create({
        command: {
          oneofKind: "trace",
          trace: Trace.create({
            containerId: id,
            operation: {
              oneofKind: "create",
              create: TraceCreateRequest.create({
                session,
                force: flags.getBool("force"),
              }),
            },
          }),
        },
      }),
    };
  }

  if (op === "delete") {
    const flags = new FlagSet(
      "runsc trace delete",
      "runsc [全局选项] trace delete --name <名称> <容器 ID>",
    );
    flags.string("name", "", "要删除的 trace 会话`名称`");
    const pos = helpAware(flags, () => flags.parse(rest));
    if (pos === undefined) {
      return { local: () => {} };
    }
    const id = requireContainerId("trace delete", pos);
    const name = flags.getString("name");
    if (name === "") {
      throw new UsageError("runsc trace delete: 需要 --name");
    }
    return {
      start: Start.create({
        command: {
          oneofKind: "trace",
          trace: Trace.create({
            containerId: id,
            operation: { oneofKind: "deleteName", deleteName: name },
          }),
        },
      }),
    };
  }

  if (op === "list" || op === "metadata" || op === "stream") {
    const flags = new FlagSet(`runsc trace ${op}`, `runsc [全局选项] trace ${op} <容器 ID>`);
    const pos = helpAware(flags, () => flags.parse(rest));
    if (pos === undefined) {
      return { local: () => {} };
    }
    const id = requireContainerId(`trace ${op}`, pos);
    const operation: Trace["operation"] =
      op === "list"
        ? { oneofKind: "list", list: Empty.create() }
        : op === "metadata"
          ? { oneofKind: "metadata", metadata: Empty.create() }
          : { oneofKind: "stream", stream: Empty.create() };
    return {
      start: Start.create({
        command: {
          oneofKind: "trace",
          trace: Trace.create({ containerId: id, operation }),
        },
      }),
    };
  }

  throw new UsageError(`runsc trace: 未知子命令 "${op}"`);
}

export function parseMetricExport(args: readonly string[]): ParsedCommand {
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
    start: Start.create({
      command: {
        oneofKind: "exportMetrics",
        exportMetrics: ExportMetrics.create({
          containerId: requireContainerId("export-metrics", pos),
          prefix: flags.getString("exporter-prefix"),
          filter: flags.getString("sandbox-metrics-filter"),
        }),
      },
    }),
  };
}

export function parseMetricServer(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc metric-server",
    "runsc [全局选项] metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]",
  );
  flags.string("listen", "127.0.0.1:8080", "Mac 回环监听`地址`，端口 0 由系统分配");
  flags.string("exporter-prefix", "runsc_", "Prometheus 指标名前缀");
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError(`runsc metric-server: 不接受位置参数，收到 [${pos.join(" ")}]`);
  }
  const config = {
    address: flags.getString("listen"),
    prefix: flags.getString("exporter-prefix"),
  };
  validateMetricServerConfig(config);
  return { metricServer: config };
}

export function parsePlatforms(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc help platforms",
    "runsc [全局选项] help platforms\n列出 Android 运行时支持的 Sentry 平台。",
  );
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 0) {
    throw new UsageError(`runsc help platforms: 不接受位置参数，收到 [${pos.join(" ")}]`);
  }
  return {
    start: Start.create({
      command: { oneofKind: "listPlatforms", listPlatforms: ListPlatforms.create() },
    }),
  };
}

export function parseSyscalls(args: readonly string[]): ParsedCommand {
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
    return { local: () => {} };
  }
  const id = requireContainerId("help syscalls", pos);
  const rawFormat = flags.getString("format");
  let format: SyscallsRequest_Format;
  switch (rawFormat.toUpperCase()) {
    case "TABLE":
      format = SyscallsRequest_Format.TABLE;
      break;
    case "CSV":
      format = SyscallsRequest_Format.CSV;
      break;
    case "JSON":
      format = SyscallsRequest_Format.JSON;
      break;
    default:
      throw new UsageError(`runsc help syscalls: 不支持的格式 "${rawFormat}"`);
  }
  const filename = flags.getString("filename");
  return {
    start: Start.create({
      command: {
        oneofKind: "syscalls",
        syscalls: SyscallsRequest.create({
          containerId: id,
          os: flags.getString("os"),
          arch: flags.getString("arch"),
          format,
        }),
      },
    }),
    stdoutPath: filename !== "" ? filename : undefined,
  };
}
