import * as os from "os";
import * as sys from "rose:sys";
import { concat, decode, RoseError, trimSpace, utf8 } from "./io";
import { decode as decodeProto } from "./proto";

const kSupervisorService =
  "com.github.rosetta.app/com.github.rosetta.core.SupervisorService";
const kAttachScheme = "content://com.github.rosetta.app.rose/attach";

export interface ExecResult {
  stdout: Uint8Array;
  stderr: Uint8Array;
  exitCode: number;
  timedOut: boolean;
  spawnError: string;
}

function exitCodeOf(status: number): number {
  if ((status & 0x7f) === 0) {
    return (status >> 8) & 0xff;
  }
  return 128 + (status & 0x7f);
}

/** 异步执行子进程：stdout/stderr 全收，超时后 SIGKILL。 */
export function runProcess(argv: string[], timeoutMs: number): Promise<ExecResult> {
  return new Promise((resolve) => {
    const stdoutPipe = os.pipe();
    const stderrPipe = os.pipe();
    const stdoutRead = stdoutPipe[0]!;
    const stdoutWrite = stdoutPipe[1]!;
    const stderrRead = stderrPipe[0]!;
    const stderrWrite = stderrPipe[1]!;
    let pid = -1;
    try {
      pid = os.exec(argv, {
        block: false,
        usePath: true,
        stdout: stdoutWrite,
        stderr: stderrWrite,
      });
    } catch (error) {
      sys.close(stdoutRead);
      sys.close(stdoutWrite);
      sys.close(stderrRead);
      sys.close(stderrWrite);
      resolve({
        stdout: new Uint8Array(0),
        stderr: new Uint8Array(0),
        exitCode: 127,
        timedOut: false,
        spawnError: error instanceof Error ? error.message : String(error),
      });
      return;
    }
    sys.close(stdoutWrite);
    sys.close(stderrWrite);

    const outChunks: Uint8Array[] = [];
    const errChunks: Uint8Array[] = [];
    let openFds = 2;
    let timedOut = false;
    let settled = false;
    const timer = os.setTimeout(() => {
      timedOut = true;
      os.kill(pid, 9);
    }, timeoutMs);

    const finish = (): void => {
      if (settled) {
        return;
      }
      settled = true;
      os.clearTimeout(timer);
      let status = pid << 8;
      const waited = os.waitpid(pid, 0);
      if (waited !== null) {
        status = waited[1];
      }
      resolve({
        stdout: concat(outChunks),
        stderr: concat(errChunks),
        exitCode: exitCodeOf(status),
        timedOut,
        spawnError: "",
      });
    };

    const pump = (fd: number, sink: Uint8Array[], onEof: () => void): void => {
      os.setReadHandler(fd, () => {
        for (;;) {
          const chunk = sys.read(fd, 65536);
          if (chunk === null) {
            return;
          }
          if (chunk.byteLength === 0) {
            os.setReadHandler(fd, null);
            sys.close(fd);
            onEof();
            return;
          }
          sink.push(new Uint8Array(chunk));
        }
      });
    };

    const closed = (): void => {
      openFds -= 1;
      if (openFds === 0) {
        finish();
      }
    };
    pump(stdoutRead, outChunks, closed);
    pump(stderrRead, errChunks, closed);
  });
}

export interface DeviceOptions {
  serial: string;
}

export class Device {
  serial: string;

  constructor(serial: string) {
    this.serial = serial;
  }

  async resolve(): Promise<void> {
    const result = await this.run(["get-serialno"], 15000);
    const serial = trimSpace(decode(result));
    if (serial === "" || serial === "unknown" || serial.includes("\n") || serial.includes("\r")) {
      throw new RoseError(`adb 未选择唯一在线设备: "${serial}"`);
    }
    this.serial = serial;
  }

  async startSupervisor(): Promise<void> {
    const output = decode(await this.run(["shell", "am", "start-foreground-service", "-n", kSupervisorService], 15000));
    const trimmed = trimSpace(output);
    if (!trimmed.startsWith("Starting service: Intent") || output.includes("Error") ||
        output.includes("Exception")) {
      throw new RoseError("supervisor 启动被拒绝: " + trimmed);
    }
  }

  async forward(remote: string, timeoutMs = 15000): Promise<number> {
    const output = trimSpace(decode(await this.run(["forward", "tcp:0", remote], timeoutMs)));
    const port = Number(output);
    if (output === "" || !Number.isInteger(port) || port <= 0 || port > 65535) {
      throw new RoseError(`adb forward 没有返回端口: "${output}"`);
    }
    return port;
  }

  async removeForward(port: number): Promise<void> {
    await this.run(["forward", "--remove", `tcp:${port}`], 5000);
  }

  async reverse(devicePort: number, hostPort: number): Promise<void> {
    await this.run(
      ["reverse", "--no-rebind", `tcp:${devicePort}`, `tcp:${hostPort}`],
      15000,
    );
  }

  async removeReverse(port: number): Promise<void> {
    await this.run(["reverse", "--remove", `tcp:${port}`], 5000);
  }

  private async run(args: string[], timeoutMs: number): Promise<Uint8Array> {
    const argv = ["adb"];
    if (this.serial !== "") {
      argv.push("-s", this.serial);
    }
    argv.push(...args);
    const result = await runProcess(argv, timeoutMs);
    if (result.spawnError !== "" || result.timedOut || result.exitCode !== 0) {
      const reason = result.spawnError !== ""
        ? result.spawnError
        : result.timedOut
          ? "context deadline exceeded"
          : `exit status ${result.exitCode}`;
      throw new RoseError(`adb [${args.join(" ")}]: ${reason}: ${trimSpace(decode(result.stdout))}`);
    }
    return result.stdout;
  }
}

/** adb reverse 隧道：设备回连宿主端口，Attach 令牌由 content provider 同步确认。 */
export class ReverseBridge {
  private devicePort = 0;

  constructor(private readonly device: Device) {}

  async open(hostPort: number): Promise<void> {
    await this.device.resolve();
    let port = hostPort;
    let lastError = "";
    for (let attempt = 0; attempt < 3; attempt += 1) {
      try {
        await this.device.reverse(port, hostPort);
        this.devicePort = port;
        return;
      } catch (error) {
        lastError = error instanceof Error ? error.message : String(error);
        if (!lastError.includes("cannot rebind") && !lastError.includes("cannot bind listener")) {
          throw new RoseError(lastError);
        }
        port = randomEphemeralPort();
      }
    }
    throw new RoseError(lastError);
  }

  async attach(token: string): Promise<void> {
    const uri = `${kAttachScheme}/${this.devicePort}/${token}`;
    const argv = ["adb"];
    if (this.device.serial !== "") {
      argv.push("-s", this.device.serial);
    }
    argv.push("shell", "-T", "content", "read", "--uri", `'${uri}'`);
    const result = await runProcess(argv, 10000);
    const diagnostics = trimSpace(decode(result.stderr)).split(token).join("<redacted>");
    if (result.timedOut) {
      throw new RoseError("设备接入超时: " + diagnostics);
    }
    if (result.stdout.byteLength === 0) {
      const reason = result.spawnError !== ""
        ? result.spawnError
        : `exit status ${result.exitCode}`;
      throw new RoseError(`设备接入无回执: ${reason}: ${diagnostics}`);
    }
    let reply: Record<string, unknown>;
    try {
      reply = decodeProto("rosetta.runsc.AttachResult", result.stdout);
    } catch {
      throw new RoseError("设备接入回执无法解析: " + diagnostics);
    }
    if (reply["accepted"] !== undefined) {
      return;
    }
    if (typeof reply["error"] === "string") {
      throw new RoseError("设备接入拒绝: " + reply["error"]);
    }
    throw new RoseError("设备接入回执缺少结果");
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
  const raw = parseInt(sys.randomHex(2), 16) & 0xffff;
  return 1024 + (raw % (65536 - 1024));
}

export function tokenHex(): string {
  return sys.randomHex(8);
}

export { utf8 };
