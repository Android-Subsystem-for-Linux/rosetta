import childProcess from "node:child_process";
import crypto from "node:crypto";
import { AttachResult } from "../build/generated/proto/rosetta/runsc/runsc";
import { DevToolsError, messageOf, trimSpace, utf8Decode } from "./io";

const SUPERVISOR_SERVICE = "com.github.rosetta.app/com.github.rosetta.worker.SupervisorService";
const ATTACH_URI_PREFIX = "content://com.github.rosetta.app.devtools/attach";
const ADB_TIMEOUT_MS = 10_000;
const ADB_CLEANUP_TIMEOUT_MS = 5_000;

export class Device {
  serial: string;

  constructor(serial = "") {
    this.serial = serial;
  }

  async resolve(signal?: AbortSignal): Promise<void> {
    const output = await this.run(["get-serialno"], ADB_TIMEOUT_MS, signal);
    const serial = trimSpace(utf8Decode(output));
    if (serial === "" || serial === "unknown" || serial.includes("\n") || serial.includes("\r")) {
      throw new DevToolsError(`adb 未选择唯一在线设备: "${serial}"`);
    }
    this.serial = serial;
  }

  async startSupervisor(signal?: AbortSignal): Promise<void> {
    const output = utf8Decode(
      await this.run(
        ["shell", "am", "start-foreground-service", "-n", SUPERVISOR_SERVICE],
        ADB_TIMEOUT_MS,
        signal,
      ),
    );
    const trimmed = trimSpace(output);
    if (
      !trimmed.startsWith("Starting service: Intent") ||
      output.includes("Error") ||
      output.includes("Exception")
    ) {
      throw new DevToolsError("supervisor 启动被拒绝: " + trimmed);
    }
  }

  async forward(remote: string, signal?: AbortSignal): Promise<number> {
    const output = trimSpace(
      utf8Decode(await this.run(["forward", "tcp:0", remote], ADB_TIMEOUT_MS, signal)),
    );
    const port = Number(output);
    if (output === "" || !Number.isInteger(port) || port <= 0 || port > 65535) {
      throw new DevToolsError(`adb forward 没有返回端口: "${output}"`);
    }
    return port;
  }

  async removeForward(port: number): Promise<void> {
    await this.run(["forward", "--remove", `tcp:${port}`], ADB_CLEANUP_TIMEOUT_MS);
  }

  async reverse(devicePort: number, hostPort: number, signal?: AbortSignal): Promise<void> {
    await this.run(
      ["reverse", "--no-rebind", `tcp:${devicePort}`, `tcp:${hostPort}`],
      ADB_TIMEOUT_MS,
      signal,
    );
  }

  async removeReverse(port: number): Promise<void> {
    await this.run(["reverse", "--remove", `tcp:${port}`], ADB_CLEANUP_TIMEOUT_MS);
  }

  private async run(
    args: readonly string[],
    timeoutMs: number,
    signal?: AbortSignal,
  ): Promise<Uint8Array> {
    const argv = this.serial !== "" ? ["-s", this.serial, ...args] : [...args];
    const result = await childProcess.execFile("adb", argv, {
      timeout: timeoutMs,
      signal,
      mergeStderr: true,
    });
    if (result.spawnError !== "" || result.aborted || result.timedOut || result.exitCode !== 0) {
      const reason =
        result.spawnError !== ""
          ? result.spawnError
          : result.aborted
            ? "context canceled"
            : result.timedOut
              ? "context deadline exceeded"
              : `exit status ${result.exitCode}`;
      const detail = trimSpace(utf8Decode(result.stdout));
      throw new DevToolsError(
        detail !== ""
          ? `adb [${argv.join(" ")}]: ${reason}: ${detail}`
          : `adb [${argv.join(" ")}]: ${reason}`,
      );
    }
    return result.stdout;
  }
}

export type AttachOutcome = "accepted" | "need_supervisor";

/** adb reverse 隧道：设备回连宿主端口，Attach 令牌由 DevToolsProvider 同步确认。 */
export class ReverseBridge {
  private devicePort = 0;

  constructor(readonly device: Device) {}

  get serial(): string {
    return this.device.serial;
  }

  async open(hostPort: number, signal?: AbortSignal): Promise<void> {
    await this.device.resolve(signal);
    let port = hostPort;
    let lastError = "";
    for (let attempt = 0; attempt < 3; attempt += 1) {
      try {
        await this.device.reverse(port, hostPort, signal);
        this.devicePort = port;
        return;
      } catch (error) {
        lastError = messageOf(error);
        if (!lastError.includes("cannot rebind") && !lastError.includes("cannot bind listener")) {
          throw error instanceof DevToolsError ? error : new DevToolsError(lastError);
        }
        port = randomEphemeralPort();
      }
    }
    throw new DevToolsError(lastError);
  }

  async attach(token: string, signal?: AbortSignal): Promise<AttachOutcome> {
    const uri = `${ATTACH_URI_PREFIX}/${this.devicePort}/${token}`;
    const argv =
      this.device.serial !== ""
        ? ["-s", this.device.serial, "shell", "-T", "content", "read", "--uri", `'${uri}'`]
        : ["shell", "-T", "content", "read", "--uri", `'${uri}'`];
    const result = await childProcess.execFile("adb", argv, {
      timeout: ADB_TIMEOUT_MS,
      signal,
      mergeStderr: false,
    });
    const diagnostic = trimSpace(utf8Decode(result.stderr)).split(token).join("<redacted>");
    if (result.stdout.length === 0) {
      const reason =
        result.spawnError !== ""
          ? result.spawnError
          : result.aborted
            ? "context canceled"
            : result.timedOut
              ? "context deadline exceeded"
              : `exit status ${result.exitCode}`;
      throw new DevToolsError(`设备接入无回执: ${reason}: ${diagnostic}`);
    }
    let reply: AttachResult;
    try {
      reply = AttachResult.fromBinary(result.stdout);
    } catch (error) {
      const hex = crypto.bytesToHex(result.stdout);
      throw new DevToolsError(`设备接入回执无法解析: ${messageOf(error)}: ${hex}: ${diagnostic}`);
    }
    switch (reply.result.oneofKind) {
      case "accepted":
        return "accepted";
      case "needSupervisor":
        return "need_supervisor";
      case "error":
        if (reply.result.error === "") {
          throw new DevToolsError("设备接入拒绝: 空错误文本");
        }
        throw new DevToolsError("设备接入拒绝: " + reply.result.error);
      default:
        throw new DevToolsError("设备接入回执缺少结果");
    }
  }

  async close(): Promise<void> {
    if (this.devicePort === 0) {
      return;
    }
    const port = this.devicePort;
    this.devicePort = 0;
    await this.device.removeReverse(port);
  }
}

export function randomEphemeralPort(): number {
  const raw = crypto.randomBytes(2);
  const value = raw[0]! | (raw[1]! << 8);
  return 1024 + (value % (65536 - 1024));
}

export function tokenHex(): string {
  return crypto.randomHex(8);
}
