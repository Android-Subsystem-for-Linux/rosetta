import process from "node:process";
import { FlagSet, HelpSignal } from "./flags";
import { UsageError, out } from "./io";

const ROOT_USAGE = `devtools [--device <序列号>] <命令> [选项] [参数]

命令:
  runsc   在设备上运行容器
  docker  把设备的 Docker Engine 转发到本机

全局选项必须放在命令前。--device 缺省取 ANDROID_SERIAL，都没有时由 adb 选择唯一设备。
使用 devtools <命令> --help 查看命令帮助。`;

export interface RootDispatch {
  help: boolean;
  device: string;
  command: "runsc" | "docker" | "";
  args: string[];
}

export function parseRootArgs(
  argv: readonly string[],
  defaultDevice: string = process.env["ANDROID_SERIAL"] ?? "",
): RootDispatch {
  let device = defaultDevice;
  const flags = new FlagSet("devtools", ROOT_USAGE);
  flags.func("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择", (value) => {
    if (value === "") {
      throw new Error("设备序列号不能为空");
    }
    device = value;
  });

  let rest: string[];
  try {
    rest = flags.parse(argv);
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(flags.usageText());
      return { help: true, device, command: "", args: [] };
    }
    throw error;
  }

  const command = rest[0];
  if (command === undefined) {
    throw new UsageError("devtools: 缺命令；使用 devtools --help 查看用法");
  }
  if (command !== "runsc" && command !== "docker") {
    throw new UsageError(`devtools: 未知命令 "${command}"`);
  }
  return { help: false, device, command, args: rest.slice(1) };
}
