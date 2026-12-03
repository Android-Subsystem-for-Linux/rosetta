import crypto from "node:crypto";
import path from "node:path";
import { ContainerConfig, Run, Start } from "../../build/generated/proto/rosetta/runsc/runsc";
import { FlagSet } from "../flags";
import { DevToolsError, UsageError, messageOf } from "../io";
import {
  applySandboxOptions,
  buildBaseOciSpec,
  mergeNetworkAnnotation,
  readSandboxOptionsFile,
  writeSpecFile,
  type Json,
} from "../spec";
import { inspectStatefile } from "../statefile";
import { helpAware, type ParseContext, type ParsedCommand } from "./runsc_types";

function validateProcessPaths(
  cmd: string,
  rootfs: string,
  cwd: string,
  argv: readonly string[],
): void {
  if (!path.isAbsolute(rootfs) || !path.isAbsolute(cwd)) {
    throw new UsageError(
      `${cmd}: rootfs 和 cwd 必须是绝对路径，rootfs="${rootfs}" cwd="${cwd}"`,
    );
  }
  if (argv.length === 0 || argv[0] === "") {
    throw new UsageError(`${cmd}: 缺少程序名`);
  }
}

function buildRunFromSpec(
  name: string,
  spec: Json,
  network: string,
  detach: boolean,
): ParsedCommand {
  if (network !== "") {
    const existing = (spec["annotations"] as Record<string, string> | undefined) ?? {};
    spec["annotations"] = mergeNetworkAnnotation(existing, network);
  }
  const id = `${name}-${crypto.randomHex(8)}`;
  const start = Start.create({
    command: {
      oneofKind: "run",
      run: Run.create({
        container: ContainerConfig.create({
          containerId: id,
          specJson: JSON.stringify(spec),
        }),
        detach,
      }),
    },
  });
  return { start, retainedId: detach ? id : "" };
}

export function parseSpec(args: readonly string[]): ParsedCommand {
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
  const bundle = flags.getString("bundle");
  return { local: () => writeSpecFile(bundle, spec) };
}

export function parseDo(args: readonly string[], ctx: ParseContext): ParsedCommand {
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
  try {
    return buildRunFromSpec("do", spec, ctx.network, false);
  } catch (error) {
    throw new UsageError(`runsc do: ${messageOf(error)}`);
  }
}

export function parseSandboxExec(args: readonly string[], ctx: ParseContext): ParsedCommand {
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
  if (!path.isAbsolute(pos[0]!)) {
    throw new UsageError(`runsc sandboxexec: 程序须为 guest 绝对路径，收到 "${pos[0]}"`);
  }
  const optionsPath = flags.getString("options");
  if (optionsPath === "") {
    throw new UsageError("runsc sandboxexec: 需要 --options");
  }
  const spec = buildBaseOciSpec(rootfs, cwd, pos);
  try {
    const options = readSandboxOptionsFile(optionsPath);
    applySandboxOptions(spec, options);
    return buildRunFromSpec("sandboxexec", spec, ctx.network, true);
  } catch (error) {
    const detail = messageOf(error);
    throw new UsageError(
      detail.startsWith("runsc sandboxexec:") ? detail : `runsc sandboxexec: ${detail}`,
    );
  }
}

export function parseStatefile(args: readonly string[]): ParsedCommand {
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
    throw new UsageError(`runsc statefile: 需要一个 Mac 镜像文件，收到 [${pos.join(" ")}]`);
  }
  const list = flags.getBool("list");
  const getKey = flags.getString("get");
  if (list && getKey !== "") {
    throw new UsageError("runsc statefile: --list 与 --get 只能指定一项");
  }
  const filePath = pos[0]!;
  const key = flags.getString("key");
  return {
    local: () => {
      try {
        inspectStatefile(filePath, key, getKey);
      } catch (error) {
        throw new DevToolsError(`runsc statefile "${filePath}": ${messageOf(error)}`);
      }
    },
  };
}
