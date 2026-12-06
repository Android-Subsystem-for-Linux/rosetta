import "./globals";
import * as os from "os";
import * as std from "std";
import * as sys from "devtools:sys";

export interface ExecFileOptions {
  timeout?: number;
  signal?: AbortSignal;
  mergeStderr?: boolean;
  cwd?: string;
  env?: Record<string, string>;
}

export interface ExecFileResult {
  stdout: Uint8Array;
  stderr: Uint8Array;
  exitCode: number;
  timedOut: boolean;
  aborted: boolean;
  spawnError: string;
}

function exitCodeOf(status: number): number {
  if ((status & 0x7f) === 0) {
    return (status >> 8) & 0xff;
  }
  return 128 + (status & 0x7f);
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const part of parts) {
    total += part.length;
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    merged.set(part, offset);
    offset += part.length;
  }
  return merged;
}

/** 贴近 Node child_process.execFile 的异步子进程执行：非阻塞管道、支持超时与 AbortSignal。 */
export function execFile(
  file: string,
  args: readonly string[],
  options: ExecFileOptions = {},
): Promise<ExecFileResult> {
  if (options.signal?.aborted === true) {
    return Promise.resolve({
      stdout: new Uint8Array(0),
      stderr: new Uint8Array(0),
      exitCode: 1,
      timedOut: false,
      aborted: true,
      spawnError: "",
    });
  }

  return new Promise((resolve) => {
    const mergeStderr = options.mergeStderr === true;
    const outPipe = os.pipe();
    if (outPipe === null) {
      resolve({
        stdout: new Uint8Array(0),
        stderr: new Uint8Array(0),
        exitCode: 127,
        timedOut: false,
        aborted: false,
        spawnError: "pipe failed",
      });
      return;
    }
    const errPipe = mergeStderr ? null : os.pipe();
    if (!mergeStderr && errPipe === null) {
      os.close(outPipe[0]);
      os.close(outPipe[1]);
      resolve({
        stdout: new Uint8Array(0),
        stderr: new Uint8Array(0),
        exitCode: 127,
        timedOut: false,
        aborted: false,
        spawnError: "pipe failed",
      });
      return;
    }

    const stdoutRead = outPipe[0];
    const stdoutWrite = outPipe[1];
    const stderrRead = errPipe === null ? -1 : errPipe[0];
    const stderrWrite = errPipe === null ? stdoutWrite : errPipe[1];

    // 读端必须设非阻塞 + FD_CLOEXEC，否则事件循环在单次回调的排空循环中会阻塞死锁。
    sys.setNonblock(stdoutRead, true);
    if (stderrRead >= 0) {
      sys.setNonblock(stderrRead, true);
    }

    // 子进程（如 adb shell -T content read）不得继承父进程 stdin，否则会抢先读走 CLI 的标准输入。
    const nullInput = os.open(sys.isWindows() ? "NUL" : "/dev/null", os.O_RDONLY);

    const execOpts: os.ExecOptions = {
      block: false,
      usePath: true,
      stdout: stdoutWrite,
      stderr: stderrWrite,
    };
    if (nullInput >= 0) {
      execOpts.stdin = nullInput;
    }
    if (options.cwd !== undefined) {
      execOpts.cwd = options.cwd;
    }
    if (options.env !== undefined) {
      execOpts.env = options.env;
    }

    let pid = -1;
    try {
      pid = os.exec([file, ...args], execOpts);
    } catch (error) {
      if (nullInput >= 0) {
        os.close(nullInput);
      }
      os.close(stdoutRead);
      os.close(stdoutWrite);
      if (errPipe !== null) {
        os.close(errPipe[0]);
        os.close(errPipe[1]);
      }
      resolve({
        stdout: new Uint8Array(0),
        stderr: new Uint8Array(0),
        exitCode: 127,
        timedOut: false,
        aborted: false,
        spawnError: error instanceof Error ? error.message : String(error),
      });
      return;
    }
    if (nullInput >= 0) {
      os.close(nullInput);
    }
    os.close(stdoutWrite);
    if (errPipe !== null) {
      os.close(errPipe[1]);
    }

    if (pid < 0) {
      os.close(stdoutRead);
      if (stderrRead >= 0) {
        os.close(stderrRead);
      }
      resolve({
        stdout: new Uint8Array(0),
        stderr: new Uint8Array(0),
        exitCode: 127,
        timedOut: false,
        aborted: false,
        spawnError: std.strerror(-pid),
      });
      return;
    }

    const outChunks: Uint8Array[] = [];
    const errChunks: Uint8Array[] = [];
    let openFds = stderrRead >= 0 ? 2 : 1;
    let timedOut = false;
    let aborted = false;
    let settled = false;
    let timerId: number | null = null;

    const killChild = (): void => {
      os.kill(pid, os.SIGKILL);
    };

    if (options.timeout !== undefined && options.timeout > 0) {
      timerId = setTimeout(() => {
        timedOut = true;
        killChild();
      }, options.timeout);
    }

    const onAbort = (): void => {
      aborted = true;
      killChild();
    };
    if (options.signal !== undefined) {
      options.signal.addEventListener("abort", onAbort, { once: true });
    }

    const finish = (): void => {
      if (settled) {
        return;
      }
      settled = true;
      if (timerId !== null) {
        clearTimeout(timerId);
        timerId = null;
      }
      if (options.signal !== undefined) {
        options.signal.removeEventListener("abort", onAbort);
      }
      const [, status] = os.waitpid(pid, 0);
      resolve({
        stdout: concatBytes(outChunks),
        stderr: concatBytes(errChunks),
        exitCode: exitCodeOf(status),
        timedOut,
        aborted,
        spawnError: "",
      });
    };

    const pump = (fd: number, sink: Uint8Array[]): void => {
      os.setReadHandler(fd, () => {
        for (;;) {
          let chunk: Uint8Array | null;
          try {
            chunk = sys.read(fd, 65536);
          } catch {
            chunk = new Uint8Array(0);
          }
          if (chunk === null) {
            return;
          }
          if (chunk.length === 0) {
            os.setReadHandler(fd, null);
            os.close(fd);
            openFds -= 1;
            if (openFds === 0) {
              finish();
            }
            return;
          }
          sink.push(chunk);
        }
      });
    };

    pump(stdoutRead, outChunks);
    if (stderrRead >= 0) {
      pump(stderrRead, errChunks);
    }
  });
}

export default { execFile };
