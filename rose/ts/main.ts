import * as std from "std";
import { runDocker } from "./commands/docker";
import { currentCancel, installSignalHandlers, runRunsc } from "./commands/runsc";
import { RoseError, UsageError, errLine, messageOf, out } from "./io";

const ROOT_USAGE = `rose [--device <序列号>] <命令> [选项] [参数]

命令:
  runsc   在设备上运行容器
  docker  把设备的 Docker Engine 转发到本机

全局选项必须放在命令前。--device 缺省取 ANDROID_SERIAL，都没有时由 adb 选择唯一设备。
使用 rose <命令> --help 查看命令帮助。`;

async function dispatch(argv: readonly string[]): Promise<number> {
  let device = std.getenv("ANDROID_SERIAL") ?? "";
  let index = 0;
  while (index < argv.length) {
    const token = argv[index]!;
    if (token === "--help" || token === "-h" || token === "-help") {
      out(ROOT_USAGE + "\n");
      return 0;
    }
    if (token === "--") {
      index += 1;
      break;
    }
    if (token === "--device" || token === "-device") {
      const value = argv[index + 1] ?? "";
      if (value === "") {
        throw new UsageError("rose: 设备序列号不能为空");
      }
      device = value;
      index += 2;
      continue;
    }
    if (token.startsWith("--device=") || token.startsWith("-device=")) {
      const value = token.slice(token.indexOf("=") + 1);
      if (value === "") {
        throw new UsageError("rose: 设备序列号不能为空");
      }
      device = value;
      index += 1;
      continue;
    }
    if (token.startsWith("-")) {
      throw new UsageError(`rose: flag provided but not defined: ${token}`);
    }
    break;
  }

  const rest = argv.slice(index);
  const command = rest[0];
  if (command === undefined) {
    throw new UsageError("rose: 缺命令；使用 rose --help 查看用法");
  }
  if (command === "runsc") {
    return runRunsc(rest.slice(1), device);
  }
  if (command === "docker") {
    return runDocker(rest.slice(1));
  }
  throw new UsageError(`rose: 未知命令 "${command}"`);
}

async function main(): Promise<void> {
  installSignalHandlers();
  try {
    const code = await dispatch(scriptArgs);
    currentCancel().cancel();
    std.exit(code);
  } catch (error) {
    if (error instanceof UsageError) {
      errLine(error.message);
      currentCancel().cancel();
      std.exit(2);
    }
    if (error instanceof RoseError) {
      errLine(error.message);
      currentCancel().cancel();
      std.exit(1);
    }
    errLine(messageOf(error));
    if (error instanceof Error && error.stack !== undefined) {
      errLine(error.stack);
    }
    currentCancel().cancel();
    std.exit(1);
  }
}

void main();
