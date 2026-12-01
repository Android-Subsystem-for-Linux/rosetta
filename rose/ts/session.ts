import * as os from "os";
import * as sys from "rose:sys";
import { Device, ReverseBridge, tokenHex } from "./adb";
import { AttachServerStream, Code, GrpcServer, failed, ok, type Status } from "./grpc";
import { errLine, messageOf, utf8 } from "./io";
import type { Message } from "./proto";

const kBootstrapDeadlineMs = 90000;
const kRetryDelayMs = 250;
const kIoBufferBytes = 65536;

export class CancelToken {
  private canceled = false;
  private readonly callbacks: (() => void)[] = [];

  get isCanceled(): boolean {
    return this.canceled;
  }

  cancel(): void {
    if (this.canceled) {
      return;
    }
    this.canceled = true;
    for (const callback of this.callbacks.splice(0)) {
      callback();
    }
  }

  onCancel(callback: () => void): () => void {
    if (this.canceled) {
      callback();
      return () => {};
    }
    this.callbacks.push(callback);
    return () => {
      const index = this.callbacks.indexOf(callback);
      if (index >= 0) {
        this.callbacks.splice(index, 1);
      }
    };
  }
}

function constantTimeEquals(a: string, b: string): boolean {
  if (a.length !== b.length) {
    return false;
  }
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  }
  return diff === 0;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => {
    os.setTimeout(() => resolve(), ms);
  });
}

export interface SessionOptions {
  /** 已解析好的 rosetta.runsc.Start 消息。 */
  start: Message;
  serial: string;
  stdinFd: number;
  writeStdout(data: Uint8Array): void;
  writeStderr(data: Uint8Array): void;
  /** stdout 定向到文件时用于在 stdout_eof 关闭它；返回 false 表示关闭失败。 */
  closeStdout?: () => boolean;
}

/** 一次 Attach 会话：本地 gRPC 服务端 + adb reverse + 设备回连。 */
export class EdgeSession {
  private readonly token: string;
  private readonly bridge: ReverseBridge;
  private readonly server: GrpcServer;
  private accepted = false;
  private committed = false;
  private terminal = false;
  private active = false;
  private retryPending = false;

  private commitWaiter: (() => void) | null = null;
  private finishWaiter: ((code: number) => void) | null = null;
  private acceptedWaiters: (() => void)[] = [];
  private finishedCode = 1;
  private finished = false;

  constructor(private readonly options: SessionOptions) {
    this.token = tokenHex();
    this.bridge = new ReverseBridge(new Device(options.serial));
    this.server = new GrpcServer((stream) => this.handleAttach(stream));
  }

  async run(cancel: CancelToken): Promise<number> {
    const port = this.server.start(0);
    try {
      return await this.runSession(cancel, port);
    } finally {
      this.server.stop();
      // 设备可能已经离线，清理失败不能改变命令本身的退出码。
      try {
        await this.bridge.close();
      } catch (error) {
        errLine("清理 adb reverse 失败: " + messageOf(error));
      }
    }
  }

  private async runSession(cancel: CancelToken, port: number): Promise<number> {
    await this.bridge.open(port);
    await this.bridge.attach(this.token);
    this.markAccepted();

    const deadline = sys.now() * 1000 + kBootstrapDeadlineMs;
    while (!this.committed) {
      if (this.finished) {
        return this.finishedCode;
      }
      if (cancel.isCanceled) {
        errLine("runsc 回拨未接入: context canceled");
        return 1;
      }
      if (sys.now() * 1000 >= deadline) {
        errLine("runsc 回拨未接入: context deadline exceeded");
        return 1;
      }
      if (this.retryPending) {
        this.retryPending = false;
        await sleep(kRetryDelayMs);
        if (this.committed || this.finished) {
          continue;
        }
        try {
          await this.bridge.attach(this.token);
        } catch (error) {
          if (!this.committed) {
            errLine("runsc 重新接入失败: " + messageOf(error));
            return 1;
          }
        }
        continue;
      }
      await this.waitForCommit(cancel, deadline);
    }

    return this.waitForFinish(cancel);
  }

  /** 等 Start 提交、会话终止、被取消或到达截止时间，然后回到外层循环判定。 */
  private waitForCommit(cancel: CancelToken, deadline: number): Promise<void> {
    return new Promise((resolve) => {
      let settled = false;
      const settle = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        os.clearTimeout(timer);
        offCancel();
        this.commitWaiter = null;
        resolve();
      };
      const remaining = Math.max(1, Math.floor(deadline - sys.now() * 1000));
      const timer = os.setTimeout(settle, remaining);
      const offCancel = cancel.onCancel(settle);
      this.commitWaiter = settle;
    });
  }

  private waitForFinish(cancel: CancelToken): Promise<number> {
    if (this.finished) {
      return Promise.resolve(this.finishedCode);
    }
    return new Promise((resolve) => {
      const offCancel = cancel.onCancel(() => {
        this.finishWaiter = null;
        resolve(1);
      });
      this.finishWaiter = (code) => {
        offCancel();
        resolve(code);
      };
    });
  }

  private markAccepted(): void {
    this.accepted = true;
    for (const waiter of this.acceptedWaiters.splice(0)) {
      waiter();
    }
    if (this.commitWaiter !== null) {
      this.commitWaiter();
    }
  }

  private markFinished(code: number): void {
    if (this.finished) {
      return;
    }
    this.finished = true;
    this.finishedCode = code;
    if (this.finishWaiter !== null) {
      this.finishWaiter(code);
    }
    if (this.commitWaiter !== null) {
      this.commitWaiter();
    }
  }

  private claim(tokens: readonly string[]): Status {
    if (tokens.length !== 1 || !constantTimeEquals(tokens[0]!, this.token)) {
      return failed(Code.unauthenticated, "runsc 接入令牌校验失败");
    }
    if (this.committed || this.terminal) {
      return failed(Code.alreadyExists, "runsc 接入会话已提交或结束");
    }
    if (this.active) {
      return failed(Code.aborted, "runsc 启动流仍被占用");
    }
    this.active = true;
    return ok();
  }

  private release(code: number, terminal: boolean, error: string): void {
    this.active = false;
    const becameTerminal = terminal || this.committed;
    this.terminal = becameTerminal;
    if (becameTerminal) {
      this.markFinished(code);
    } else {
      this.retryPending = true;
      if (this.commitWaiter !== null) {
        this.commitWaiter();
      }
    }
    if (becameTerminal && error !== "") {
      errLine("runsc 接入流中断: " + error);
    }
  }

  private async handleAttach(stream: AttachServerStream): Promise<Status> {
    const claim = this.claim(stream.tokens);
    if (claim.code !== Code.ok) {
      return claim;
    }

    let code = 1;
    let terminal = false;
    let releaseError = "";
    let started = false;
    let failing = false;
    let startRejected = false;
    let stdoutClosed = false;
    let stopStdin = (): void => {};

    const cleanup = (): void => {
      stopStdin();
      this.release(code, terminal, releaseError);
    };

    for (;;) {
      const frame = await stream.recv();
      if (frame === null) {
        releaseError = stream.isCanceled ? "context canceled" : "EOF";
        cleanup();
        return failed(Code.unavailable, releaseError);
      }
      terminal = true;
      switch (frame["kind"]) {
        case "start_supervisor": {
          if (started || failing || startRejected) {
            releaseError = "runsc 启动请求阶段非法";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          let success = true;
          let startError = "";
          try {
            await new Device(this.options.serial).startSupervisor();
          } catch (error) {
            success = false;
            startError = messageOf(error);
            startRejected = true;
          }
          terminal = false;
          if (!stream.send({ supervisor_start_result: { success, error: startError } })) {
            releaseError = "runsc 下发启动结果失败";
            cleanup();
            return failed(Code.unavailable, releaseError);
          }
          break;
        }

        case "supervisor_connected": {
          if (started || failing || startRejected) {
            releaseError = "runsc SupervisorConnected 阶段非法";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          const accepted = await this.waitAccepted(stream);
          if (!accepted) {
            terminal = false;
            releaseError = "context canceled";
            cleanup();
            return failed(Code.cancelled, releaseError);
          }
          this.committed = true;
          started = true;
          if (!stream.send({ start: this.options.start })) {
            releaseError = "runsc 下发启动命令失败";
            cleanup();
            return failed(Code.unavailable, releaseError);
          }
          if (this.commitWaiter !== null) {
            this.commitWaiter();
          }
          stopStdin = this.startStdin(stream);
          break;
        }

        case "stdout": {
          if (!started || stdoutClosed) {
            releaseError = "runsc stdout 阶段非法";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          this.options.writeStdout(frame["stdout"] as Uint8Array);
          break;
        }

        case "stdout_eof": {
          if (!started || stdoutClosed || this.options.closeStdout === undefined ||
              frame["stdout_eof"] !== true) {
            releaseError = "runsc stdout_eof 阶段非法";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          stdoutClosed = true;
          if (!this.options.closeStdout()) {
            releaseError = "runsc 关闭输出失败";
            cleanup();
            return failed(Code.internal, releaseError);
          }
          break;
        }

        case "stderr": {
          if (!started) {
            releaseError = "runsc 启动期间收到 stderr";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          this.options.writeStderr(frame["stderr"] as Uint8Array);
          break;
        }

        case "error": {
          const message = (frame["error"] as Message)["message"];
          if (typeof message !== "string" || message === "") {
            releaseError = "runsc 错误消息为空";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          this.options.writeStderr(utf8(message + "\n"));
          failing = true;
          break;
        }

        case "exit": {
          const exitCode = Number((frame["exit"] as Message)["code"] ?? 0);
          if ((!started || failing || (this.options.closeStdout !== undefined && !stdoutClosed)) &&
              exitCode === 0) {
            releaseError = "runsc 启动失败或错误之后收到成功退出码";
            cleanup();
            return failed(Code.invalidArgument, releaseError);
          }
          code = exitCode;
          releaseError = "";
          cleanup();
          return ok();
        }

        default:
          releaseError = "runsc 收到空的输出消息";
          cleanup();
          return failed(Code.invalidArgument, releaseError);
      }
      terminal = failing;
    }
  }

  private waitAccepted(stream: AttachServerStream): Promise<boolean> {
    if (this.accepted) {
      return Promise.resolve(true);
    }
    return new Promise((resolve) => {
      const done = (): void => resolve(true);
      this.acceptedWaiters.push(done);
      stream.onCancel(() => resolve(false));
    });
  }

  /** 把本机 stdin 泵成 DownFrame.stdin；EOF 时发 stdin_eof。 */
  private startStdin(stream: AttachServerStream): () => void {
    const fd = this.options.stdinFd;
    if (fd < 0) {
      stream.send({ stdin_eof: true });
      return () => {};
    }
    let stopped = false;
    const handler = (): void => {
      if (stopped) {
        return;
      }
      for (;;) {
        let chunk: ArrayBuffer | null;
        try {
          chunk = sys.read(fd, kIoBufferBytes);
        } catch {
          chunk = new ArrayBuffer(0);
        }
        if (chunk === null) {
          return;
        }
        if (chunk.byteLength === 0) {
          os.setReadHandler(fd, null);
          stream.send({ stdin_eof: true });
          return;
        }
        if (!stream.send({ stdin: new Uint8Array(chunk) })) {
          return;
        }
      }
    };
    os.setReadHandler(fd, handler);
    return () => {
      stopped = true;
      os.setReadHandler(fd, null);
    };
  }
}
