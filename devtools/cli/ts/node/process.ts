import "./globals";
import * as os from "os";
import * as std from "std";
import * as sys from "devtools:sys";
import EventEmitter from "eventemitter3";

export type SignalName = "SIGINT" | "SIGTERM";

const encoder = new TextEncoder();

function writeFdSync(fd: number, chunk: string | Uint8Array): boolean {
  const bytes = typeof chunk === "string" ? encoder.encode(chunk) : chunk;
  let offset = 0;
  while (offset < bytes.length) {
    const n = sys.write(fd, bytes.subarray(offset));
    if (n > 0) {
      offset += n;
      continue;
    }
    os.sleep(1);
  }
  return true;
}

class StdOutputStream {
  constructor(readonly fd: number) {}

  write(chunk: string | Uint8Array): boolean {
    return writeFdSync(this.fd, chunk);
  }
}

/** 标准输入流：不修改 fd 0 的非阻塞标志，每次事件循环可读触发只做单次 read 避免阻塞。 */
export class StdInputStream extends EventEmitter {
  private reading = false;
  private ended = false;

  resume(): this {
    if (this.reading || this.ended) {
      return this;
    }
    this.reading = true;
    os.setReadHandler(0, () => {
      if (!this.reading || this.ended) {
        return;
      }
      let chunk: Uint8Array | null;
      try {
        chunk = sys.read(0, 16384);
      } catch (error) {
        this.pause();
        this.emit("error", error instanceof Error ? error : new Error(String(error)));
        return;
      }
      if (chunk === null) {
        return;
      }
      if (chunk.length === 0) {
        this.ended = true;
        this.pause();
        this.emit("end");
        return;
      }
      this.emit("data", chunk);
    });
    return this;
  }

  pause(): this {
    if (!this.reading) {
      return this;
    }
    this.reading = false;
    os.setReadHandler(0, null);
    return this;
  }
}

const signalMap: Record<SignalName, number> = {
  SIGINT: os.SIGINT,
  SIGTERM: os.SIGTERM,
};

const installedSignals = new Set<SignalName>();

class ProcessEmitter extends EventEmitter {
  /** 与 Node.js 兼容：argv[0] 为可执行路径，用户参数从 argv.slice(2) 读取。 */
  readonly argv: string[] = [scriptArgs[0] ?? "devtools", scriptArgs[0] ?? "devtools", ...scriptArgs.slice(1)];
  readonly stdin = new StdInputStream();
  readonly stdout = new StdOutputStream(1);
  readonly stderr = new StdOutputStream(2);
  readonly env: Record<string, string | undefined>;

  constructor() {
    super();
    this.env = new Proxy<Record<string, string | undefined>>(
      {},
      {
        get: (_target, prop) => (typeof prop === "string" ? std.getenv(prop) : undefined),
        set: (_target, prop, value) => {
          if (typeof prop === "string") {
            if (value === undefined) {
              std.unsetenv(prop);
            } else {
              std.setenv(prop, String(value));
            }
          }
          return true;
        },
        deleteProperty: (_target, prop) => {
          if (typeof prop === "string") {
            std.unsetenv(prop);
          }
          return true;
        },
        has: (_target, prop) => typeof prop === "string" && std.getenv(prop) !== undefined,
        ownKeys: () => Object.keys(std.getenviron()),
        getOwnPropertyDescriptor: (_target, prop) => {
          if (typeof prop !== "string") {
            return undefined;
          }
          const value = std.getenv(prop);
          return value === undefined
            ? undefined
            : { configurable: true, enumerable: true, writable: true, value };
        },
      },
    );
  }

  get platform(): "win32" | "darwin" | "linux" {
    if (sys.isWindows()) {
      return "win32";
    }
    return os.platform === "darwin" ? "darwin" : "linux";
  }

  get pid(): number {
    return os.getpid();
  }

  get exitCode(): number {
    return sys.getExitCode();
  }

  set exitCode(code: number) {
    sys.setExitCode(code);
  }

  cwd(): string {
    const [dir, err] = os.getcwd();
    if (err !== 0 || dir === undefined) {
      throw new Error(`getcwd: ${std.strerror(err)}`);
    }
    return dir;
  }

  exit(code?: number): never {
    std.exit(code ?? sys.getExitCode());
  }

  override on<T extends EventEmitter.EventNames<string | symbol>>(
    event: T,
    fn: EventEmitter.EventListener<string | symbol, T>,
    context?: unknown,
  ): this {
    this.ensureSignalHook(event);
    return super.on(event, fn, context);
  }

  override once<T extends EventEmitter.EventNames<string | symbol>>(
    event: T,
    fn: EventEmitter.EventListener<string | symbol, T>,
    context?: unknown,
  ): this {
    this.ensureSignalHook(event);
    return super.once(event, fn, context);
  }

  override off<T extends EventEmitter.EventNames<string | symbol>>(
    event: T,
    fn?: EventEmitter.EventListener<string | symbol, T>,
    context?: unknown,
    once?: boolean,
  ): this {
    super.off(event, fn, context, once);
    this.maybeReleaseSignalHook(event);
    return this;
  }

  private ensureSignalHook(event: string | symbol): void {
    if (event !== "SIGINT" && event !== "SIGTERM") {
      return;
    }
    if (installedSignals.has(event)) {
      return;
    }
    installedSignals.add(event);
    os.signal(signalMap[event], () => {
      this.emit(event, event);
    });
  }

  private maybeReleaseSignalHook(event: string | symbol): void {
    if (event !== "SIGINT" && event !== "SIGTERM") {
      return;
    }
    if (this.listenerCount(event) > 0 || !installedSignals.has(event)) {
      return;
    }
    installedSignals.delete(event);
    os.signal(signalMap[event], null);
  }
}

const processObj = new ProcessEmitter();

export default processObj;
export const argv = processObj.argv;
export const env = processObj.env;
export const stdin = processObj.stdin;
export const stdout = processObj.stdout;
export const stderr = processObj.stderr;
export const cwd = (): string => processObj.cwd();
export const exit = (code?: number): never => processObj.exit(code);
