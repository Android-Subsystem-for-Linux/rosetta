import { Start } from "../../build/generated/proto/rosetta/runsc/runsc";
import { FlagSet, HelpSignal } from "../flags";
import { UsageError, out } from "../io";
import { type MetricServerConfig } from "../metrics";

export interface ParseContext {
  network: string;
  serial: string;
}

export interface PortForwardConfig {
  unixPath: string;
  localPort: number;
}

export interface ParsedCommand {
  start?: Start;
  local?: () => void;
  /** 仅用于自动生成容器 ID 的命令（sandboxexec），成功后将 ID 输出到 stdout。 */
  retainedId?: string;
  stdoutPath?: string;
  portForward?: PortForwardConfig;
  metricServer?: MetricServerConfig;
}

export function helpAware<T>(flags: FlagSet, action: () => T): T | undefined {
  try {
    return action();
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(flags.usageText());
      return undefined;
    }
    throw error;
  }
}

export function requireContainerId(cmd: string, pos: readonly string[]): string {
  if (pos.length !== 1 || pos[0] === "") {
    throw new UsageError(`runsc ${cmd}: 需要一个容器 ID，收到 [${pos.join(" ")}]`);
  }
  return pos[0]!;
}
