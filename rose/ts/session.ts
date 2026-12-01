import crypto from "node:crypto";
import type EventEmitter from "eventemitter3";
import {
  DownFrame,
  Start,
  SupervisorStartResult,
} from "../build/generated/proto/rosetta/runsc/runsc";
import { Device, ReverseBridge, tokenHex } from "./adb";
import { AttachServerStream, Code, GrpcServer, failed, ok, type Status } from "./grpc";
import { errLine, messageOf, utf8Encode } from "./io";

const BOOTSTRAP_DEADLINE_MS = 90_000;
const RETRY_DELAY_MS = 250;

export interface ReadableInput extends EventEmitter {
  resume(): unknown;
  pause(): unknown;
}

export interface EdgeSessionOptions {
  start: Start;
  serial: string;
  /** null 表示无输入（立即发 stdin_eof）；非空时监听 data/end/error 事件泵送 DownFrame.stdin。 */
  input: ReadableInput | null;
  writeStdout(data: Uint8Array): void;
  writeStderr(data: Uint8Array): void;
  /** stdout 定向到 socket 时在 stdout_eof 执行半关闭；返回 false 或抛错表示失败。 */
  closeStdout?: () => boolean;
  /** 仅测试或特殊转发注入自定义 FGS 启动动作。 */
  startSupervisor?: (signal: AbortSignal) => Promise<void>;
  /** 仅测试注入固定 token。 */
  token?: string;
}

function constantTimeStringEquals(a: string, b: string): boolean {
  return crypto.timingSafeEqual(utf8Encode(a), utf8Encode(b));
}

function sleepAbortable(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) {
    return Promise.resolve(false);
  }
  return new Promise((resolve) => {
    const onAbort = (): void => {
      clearTimeout(timer);
      resolve(false);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve(true);
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/** 一次 RunscEdge.Attach 会话：本地 h2c gRPC 服务端 + adb reverse + 状态机与重连。 */
export class EdgeSession {
  readonly token: string;
  private readonly bridge: ReverseBridge;
  private readonly server: GrpcServer;
  private accepted = false;
  private committed = false;
  private terminal = false;
  private active = false;
  private retryPending = false;
  private finished = false;
  private finishedCode = 1;

  private commitWaiter: (() => void) | null = null;
  private finishWaiter: ((code: number) => void) | null = null;
  private acceptedWaiters: (() => void)[] = [];

  constructor(private readonly options: EdgeSessionOptions) {
    this.token = options.token ?? tokenHex();
    this.bridge = new ReverseBridge(new Device(options.serial));
    this.server = new GrpcServer((stream) => this.handleAttach(stream));
  }

  get isCommitted(): boolean {
    return this.committed;
  }

  get isFinished(): boolean {
    return this.finished;
  }

  markAccepted(): void {
    this.accepted = true;
    for (const waiter of this.acceptedWaiters.splice(0)) {
      waiter();
    }
    this.commitWaiter?.();
  }

  /** 启动无 adb 绑定的本地 gRPC 服务端（用于环回单元测试）。 */
  startServer(port = 0): number {
    return this.server.start(port);
  }

  async stopServer(graceful = true): Promise<void> {
    await this.server.stop(graceful);
  }

  waitFinished(signal: AbortSignal): Promise<number> {
    return this.waitForFinish(signal);
  }

  async run(signal: AbortSignal): Promise<number> {
    const port = this.server.start(0);
    let graceful = false;
    try {
      const code = await this.runSession(signal, port);
      graceful = this.finished;
      return code;
    } finally {
      await this.server.stop(graceful);
      try {
        await this.bridge.close();
      } catch (error) {
        errLine("runsc 隧道释放失败: " + messageOf(error));
      }
    }
  }

  private async runSession(signal: AbortSignal, port: number): Promise<number> {
    const bootstrapTimerController = new AbortController();
    const bootstrapTimer = setTimeout(() => {
      bootstrapTimerController.abort(new Error("context deadline exceeded"));
    }, BOOTSTRAP_DEADLINE_MS);
    const bootstrapSignal = AbortSignal.any([signal, bootstrapTimerController.signal]);
    try {
      try {
        await this.bridge.open(port, bootstrapSignal);
      } catch (error) {
        this.writeStderrLine("runsc adb 接入失败: " + messageOf(error));
        return 1;
      }
      try {
        await this.bridge.attach(this.token, bootstrapSignal);
      } catch (error) {
        this.writeStderrLine("runsc 引导失败: " + messageOf(error));
        return 1;
      }
      this.markAccepted();

      const deadline = performance.now() + BOOTSTRAP_DEADLINE_MS;
      while (!this.committed) {
        if (this.finished) {
          return this.finishedCode;
        }
        if (signal.aborted) {
          this.writeStderrLine("runsc 回拨未接入: context canceled");
          return 1;
        }
        if (performance.now() >= deadline) {
          this.writeStderrLine("runsc 回拨未接入: context deadline exceeded");
          return 1;
        }
        if (this.retryPending) {
          this.retryPending = false;
          const slept = await sleepAbortable(RETRY_DELAY_MS, bootstrapSignal);
          if (!slept) {
            continue;
          }
          if (this.committed || this.finished) {
            continue;
          }
          try {
            await this.bridge.attach(this.token, bootstrapSignal);
          } catch (error) {
            if (!this.committed) {
              this.writeStderrLine("runsc 重新接入失败: " + messageOf(error));
              return 1;
            }
          }
          continue;
        }
        await this.waitForCommit(signal, deadline);
      }
    } finally {
      clearTimeout(bootstrapTimer);
    }

    return this.waitForFinish(signal);
  }

  private waitForCommit(signal: AbortSignal, deadline: number): Promise<void> {
    return new Promise((resolve) => {
      let settled = false;
      const settle = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        clearTimeout(timer);
        signal.removeEventListener("abort", settle);
        this.commitWaiter = null;
        resolve();
      };
      const remaining = Math.max(1, Math.floor(deadline - performance.now()));
      const timer = setTimeout(settle, remaining);
      signal.addEventListener("abort", settle, { once: true });
      this.commitWaiter = settle;
    });
  }

  private waitForFinish(signal: AbortSignal): Promise<number> {
    if (this.finished) {
      return Promise.resolve(this.finishedCode);
    }
    if (signal.aborted) {
      return Promise.resolve(1);
    }
    return new Promise((resolve) => {
      const onAbort = (): void => {
        this.finishWaiter = null;
        resolve(1);
      };
      signal.addEventListener("abort", onAbort, { once: true });
      this.finishWaiter = (code) => {
        signal.removeEventListener("abort", onAbort);
        resolve(code);
      };
    });
  }

  private writeStderrLine(message: string): void {
    try {
      this.options.writeStderr(utf8Encode(message + "\n"));
    } catch {
      // stderr 已关闭时忽略。
    }
  }

  private markFinished(code: number): void {
    if (this.finished) {
      return;
    }
    this.finished = true;
    this.finishedCode = code;
    this.finishWaiter?.(code);
    this.commitWaiter?.();
  }

  private claim(tokens: readonly string[]): Status {
    if (tokens.length !== 1 || !constantTimeStringEquals(tokens[0]!, this.token)) {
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
    if (becameTerminal && error !== "") {
      this.writeStderrLine("runsc 接入流中断: " + error);
    }
    if (becameTerminal) {
      this.markFinished(code);
    } else {
      this.retryPending = true;
      this.commitWaiter?.();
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
    let stopInput = (): void => {};

    // 先由调用方发 trailers，再在 microtask 后通知会话结束，确保 trailers 先刷出再停 server。
    const finishAndRelease = (status: Status): Status => {
      stopInput();
      stream.finish(status);
      this.release(code, terminal, releaseError);
      return status;
    };

    for (;;) {
      const { frame, error: recvErr } = await stream.recv();
      if (frame === null) {
        releaseError = recvErr || "EOF";
        return finishAndRelease(failed(Code.unavailable, releaseError));
      }
      // 只有首次提交 Start 之前的传输层断连才允许替代流重连。
      terminal = true;
      switch (frame.kind.oneofKind) {
        case "startSupervisor": {
          if (started || failing || startRejected) {
            releaseError = "runsc 启动请求阶段非法";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          let success = true;
          let startError = "";
          try {
            if (this.options.startSupervisor !== undefined) {
              await this.options.startSupervisor(stream.signal);
            } else {
              // 使用 bridge 已固定好的设备序列号，避免未传 --device 时再次模糊选择设备。
              await this.bridge.device.startSupervisor(stream.signal);
            }
          } catch (error) {
            success = false;
            startError = messageOf(error);
            startRejected = true;
          }
          terminal = false;
          const reply = DownFrame.create({
            kind: {
              oneofKind: "supervisorStartResult",
              supervisorStartResult: SupervisorStartResult.create({
                success,
                error: startError,
              }),
            },
          });
          if (!stream.send(reply)) {
            releaseError = "runsc 下发启动结果失败";
            return finishAndRelease(failed(Code.unavailable, releaseError));
          }
          break;
        }

        case "supervisorConnected": {
          if (started || failing || startRejected) {
            releaseError = "runsc SupervisorConnected 阶段非法";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          const accepted = await this.waitAccepted(stream);
          if (!accepted) {
            terminal = false;
            releaseError = "context canceled";
            return finishAndRelease(failed(Code.cancelled, releaseError));
          }
          this.committed = true;
          started = true;
          const startFrame = DownFrame.create({
            kind: { oneofKind: "start", start: this.options.start },
          });
          if (!stream.send(startFrame)) {
            releaseError = "runsc 下发启动命令失败";
            return finishAndRelease(failed(Code.unavailable, releaseError));
          }
          this.commitWaiter?.();
          stopInput = this.startInput(stream);
          break;
        }

        case "stdout": {
          if (!started || stdoutClosed) {
            releaseError = "runsc stdout 阶段非法";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          try {
            this.options.writeStdout(frame.kind.stdout);
          } catch (error) {
            releaseError = messageOf(error);
            return finishAndRelease(failed(Code.internal, releaseError));
          }
          break;
        }

        case "stdoutEof": {
          if (
            !started ||
            stdoutClosed ||
            this.options.closeStdout === undefined ||
            frame.kind.stdoutEof !== true
          ) {
            releaseError = "runsc stdout_eof 阶段非法";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          stdoutClosed = true;
          try {
            if (!this.options.closeStdout()) {
              releaseError = "runsc 关闭输出失败";
              return finishAndRelease(failed(Code.internal, releaseError));
            }
          } catch (error) {
            releaseError = messageOf(error);
            return finishAndRelease(failed(Code.internal, releaseError));
          }
          break;
        }

        case "stderr": {
          if (!started) {
            releaseError = "runsc 启动期间收到 stderr";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          try {
            this.options.writeStderr(frame.kind.stderr);
          } catch (error) {
            releaseError = messageOf(error);
            return finishAndRelease(failed(Code.internal, releaseError));
          }
          break;
        }

        case "error": {
          const message = frame.kind.error.message;
          if (message === "") {
            releaseError = "runsc 错误消息为空";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          try {
            this.options.writeStderr(utf8Encode(message + "\n"));
          } catch (error) {
            releaseError = messageOf(error);
            return finishAndRelease(failed(Code.internal, releaseError));
          }
          failing = true;
          break;
        }

        case "exit": {
          const exitCode = frame.kind.exit.code;
          if (
            (!started ||
              failing ||
              (this.options.closeStdout !== undefined && !stdoutClosed)) &&
            exitCode === 0
          ) {
            releaseError = "runsc 启动失败或错误之后收到成功退出码";
            return finishAndRelease(failed(Code.invalidArgument, releaseError));
          }
          code = exitCode;
          releaseError = "";
          return finishAndRelease(ok());
        }

        default:
          releaseError = "runsc 收到空的输出消息";
          return finishAndRelease(failed(Code.invalidArgument, releaseError));
      }
      terminal = failing;
    }
  }

  private waitAccepted(stream: AttachServerStream): Promise<boolean> {
    if (this.accepted) {
      return Promise.resolve(true);
    }
    if (stream.signal.aborted) {
      return Promise.resolve(false);
    }
    return new Promise((resolve) => {
      let settled = false;
      const onAccepted = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        stream.signal.removeEventListener("abort", onAbort);
        resolve(true);
      };
      const onAbort = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        const idx = this.acceptedWaiters.indexOf(onAccepted);
        if (idx >= 0) {
          this.acceptedWaiters.splice(idx, 1);
        }
        resolve(false);
      };
      this.acceptedWaiters.push(onAccepted);
      stream.signal.addEventListener("abort", onAbort, { once: true });
    });
  }

  private startInput(stream: AttachServerStream): () => void {
    const input = this.options.input;
    if (input === null) {
      stream.send(DownFrame.create({ kind: { oneofKind: "stdinEof", stdinEof: true } }));
      return () => {};
    }
    let stopped = false;

    const onData = (chunk: Uint8Array): void => {
      if (stopped || chunk.length === 0) {
        return;
      }
      if (!stream.send(DownFrame.create({ kind: { oneofKind: "stdin", stdin: chunk } }))) {
        cleanup();
      }
    };

    const onEnd = (): void => {
      if (stopped) {
        return;
      }
      cleanup();
      stream.send(DownFrame.create({ kind: { oneofKind: "stdinEof", stdinEof: true } }));
    };

    const onError = (): void => {
      if (stopped) {
        return;
      }
      cleanup();
      stream.send(DownFrame.create({ kind: { oneofKind: "stdinEof", stdinEof: true } }));
    };

    const cleanup = (): void => {
      if (stopped) {
        return;
      }
      stopped = true;
      input.off("data", onData);
      input.off("end", onEnd);
      input.off("error", onError);
      input.pause();
    };

    input.on("data", onData);
    input.on("end", onEnd);
    input.on("error", onError);
    input.resume();
    return cleanup;
  }
}
