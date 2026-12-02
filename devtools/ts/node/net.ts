import "./globals";
import * as os from "os";
import * as std from "std";
import * as npipe from "devtools:npipe";
import * as sys from "devtools:sys";
import EventEmitter from "eventemitter3";
import fs from "./fs";
import { formatHostPort, isIP, isLoopbackIP, splitHostPort } from "./net_addr";
import path from "./path";

export { formatHostPort, isIP, isLoopbackIP, splitHostPort };

const encoder = new TextEncoder();
const kReadChunkBytes = 65536;
const kHighWaterMark = 256 * 1024;

export interface AddressInfo {
  address: string;
  port: number;
  family: "IPv4" | "IPv6";
}

export interface Socket extends EventEmitter {
  readonly destroyed: boolean;
  readonly writableLength: number;
  write(chunk: Uint8Array | string): boolean;
  end(chunk?: Uint8Array | string): void;
  destroy(error?: Error): void;
  pause(): void;
  resume(): void;
}

/** 基于非阻塞 POSIX fd 的双向异步流，写队列经事件循环排空，绝不阻塞主循环。 */
export class PosixSocket extends EventEmitter implements Socket {
  private readonly writeQueue: Uint8Array[] = [];
  private queuedBytes = 0;
  private writeArmed = false;
  private readPaused = false;
  private readEnded = false;
  private writeEnded = false;
  private shutdownSent = false;
  private _destroyed = false;

  constructor(private fd: number) {
    super();
    this.armRead();
  }

  get destroyed(): boolean {
    return this._destroyed;
  }

  get writableLength(): number {
    return this.queuedBytes;
  }

  write(chunk: Uint8Array | string): boolean {
    if (this._destroyed || this.writeEnded) {
      return false;
    }
    const bytes = typeof chunk === "string" ? encoder.encode(chunk) : chunk;
    if (bytes.length === 0) {
      return this.queuedBytes < kHighWaterMark;
    }
    if (this.writeQueue.length === 0) {
      try {
        const n = sys.write(this.fd, bytes);
        if (n >= bytes.length) {
          return true;
        }
        const rest = n > 0 ? bytes.subarray(n) : bytes;
        this.writeQueue.push(rest.slice());
        this.queuedBytes += rest.length;
        this.armWrite();
        return this.queuedBytes < kHighWaterMark;
      } catch (error) {
        this.destroy(error instanceof Error ? error : new Error(String(error)));
        return false;
      }
    }
    this.writeQueue.push(bytes.slice());
    this.queuedBytes += bytes.length;
    this.armWrite();
    return this.queuedBytes < kHighWaterMark;
  }

  end(chunk?: Uint8Array | string): void {
    if (this._destroyed || this.writeEnded) {
      return;
    }
    if (chunk !== undefined) {
      this.write(chunk);
    }
    this.writeEnded = true;
    if (this.writeQueue.length === 0) {
      this.finishWrite();
    }
  }

  pause(): void {
    if (this.readPaused || this._destroyed || this.readEnded) {
      return;
    }
    this.readPaused = true;
    os.setReadHandler(this.fd, null);
  }

  resume(): void {
    if (!this.readPaused || this._destroyed || this.readEnded) {
      return;
    }
    this.readPaused = false;
    this.armRead();
  }

  destroy(error?: Error): void {
    if (this._destroyed) {
      return;
    }
    this._destroyed = true;
    this.writeQueue.length = 0;
    this.queuedBytes = 0;
    os.setReadHandler(this.fd, null);
    this.disarmWrite();
    const closing = this.fd;
    this.fd = -1;
    if (closing >= 0) {
      try {
        sys.shutdownBoth(closing);
      } catch {
        // 忽略未连接或已关闭 socket 的 shutdown 错误。
      }
      os.close(closing);
    }
    if (error !== undefined) {
      this.emit("error", error);
    }
    this.emit("close", error !== undefined);
  }

  private armRead(): void {
    if (this._destroyed || this.readEnded || this.readPaused) {
      return;
    }
    os.setReadHandler(this.fd, () => this.onReadable());
  }

  private onReadable(): void {
    if (this._destroyed || this.readPaused) {
      return;
    }
    for (;;) {
      let chunk: Uint8Array | null;
      try {
        chunk = sys.read(this.fd, kReadChunkBytes);
      } catch (error) {
        this.destroy(error instanceof Error ? error : new Error(String(error)));
        return;
      }
      if (chunk === null) {
        return;
      }
      if (chunk.length === 0) {
        this.readEnded = true;
        os.setReadHandler(this.fd, null);
        this.emit("end");
        if (this.shutdownSent && !this._destroyed) {
          this.destroy();
        }
        return;
      }
      this.emit("data", chunk);
      if (this._destroyed || this.readPaused) {
        return;
      }
    }
  }

  private armWrite(): void {
    if (this.writeArmed || this._destroyed) {
      return;
    }
    this.writeArmed = true;
    os.setWriteHandler(this.fd, () => this.flushWrites());
  }

  private disarmWrite(): void {
    if (!this.writeArmed) {
      return;
    }
    this.writeArmed = false;
    if (this.fd >= 0) {
      os.setWriteHandler(this.fd, null);
    }
  }

  private flushWrites(): void {
    if (this._destroyed) {
      return;
    }
    while (this.writeQueue.length > 0) {
      const head = this.writeQueue[0]!;
      let n: number;
      try {
        n = sys.write(this.fd, head);
      } catch (error) {
        this.destroy(error instanceof Error ? error : new Error(String(error)));
        return;
      }
      if (n < 0) {
        return;
      }
      if (n >= head.length) {
        this.writeQueue.shift();
        this.queuedBytes -= head.length;
      } else {
        this.writeQueue[0] = head.subarray(n);
        this.queuedBytes -= n;
        return;
      }
    }
    this.disarmWrite();
    this.emit("drain");
    if (this.writeEnded) {
      this.finishWrite();
    }
  }

  private finishWrite(): void {
    if (this._destroyed || this.shutdownSent) {
      return;
    }
    this.shutdownSent = true;
    try {
      sys.shutdownWrite(this.fd);
    } catch {
      // 对端已断开时忽略 shutdown 错误。
    }
    if (this.readEnded) {
      this.destroy();
    }
  }
}

/** 适配 Windows 命名管道到同一 Socket 接口；数据由 NamedPipeServer 的 wakeFd 驱动。 */
class PipeSocket extends EventEmitter implements Socket {
  private _destroyed = false;
  private readEnded = false;
  private readPaused = false;
  private writeEnded = false;

  constructor(
    private readonly raw: npipe.NamedPipeSocket,
    private readonly onCloseHook: () => void,
  ) {
    super();
  }

  get destroyed(): boolean {
    return this._destroyed;
  }

  get writableLength(): number {
    return 0;
  }

  /** @internal 由所属 NamedPipeServer 在 wakeFd 就绪时调用。 */
  _pump(): void {
    if (this._destroyed || this.readEnded || this.readPaused) {
      return;
    }
    for (;;) {
      const chunk = this.raw.read(kReadChunkBytes);
      if (chunk === null) {
        return;
      }
      if (chunk.length === 0) {
        this.readEnded = true;
        this.emit("end");
        if (this.writeEnded && !this._destroyed) {
          this.destroy();
        }
        return;
      }
      this.emit("data", chunk);
      if (this._destroyed || this.readPaused) {
        return;
      }
    }
  }

  write(chunk: Uint8Array | string): boolean {
    if (this._destroyed || this.writeEnded) {
      return false;
    }
    const bytes = typeof chunk === "string" ? encoder.encode(chunk) : chunk;
    if (bytes.length === 0) {
      return true;
    }
    try {
      this.raw.write(bytes);
      return true;
    } catch (error) {
      this.destroy(error instanceof Error ? error : new Error(String(error)));
      return false;
    }
  }

  end(chunk?: Uint8Array | string): void {
    if (this._destroyed || this.writeEnded) {
      return;
    }
    if (chunk !== undefined) {
      this.write(chunk);
    }
    this.writeEnded = true;
    try {
      this.raw.shutdownWrite();
    } catch {
      // 忽略对端已关闭的管道。
    }
    if (this.readEnded && !this._destroyed) {
      this.destroy();
    }
  }

  pause(): void {
    this.readPaused = true;
  }

  resume(): void {
    if (!this.readPaused || this._destroyed || this.readEnded) {
      return;
    }
    this.readPaused = false;
    setTimeout(() => this._pump(), 0);
  }

  destroy(error?: Error): void {
    if (this._destroyed) {
      return;
    }
    this._destroyed = true;
    this.onCloseHook();
    this.raw.close();
    if (error !== undefined) {
      this.emit("error", error);
    }
    this.emit("close", error !== undefined);
  }
}

export interface ListenTcpOptions {
  host?: string;
  port: number;
  backlog?: number;
}

export class Server extends EventEmitter {
  private fd = -1;
  private boundAddress: AddressInfo | string | null = null;
  private unixPath: string | null = null;
  private pipeServer: npipe.NamedPipeServer | null = null;
  private readonly pipeSockets = new Set<PipeSocket>();
  private closed = false;

  constructor(connectionListener?: (socket: Socket) => void) {
    super();
    if (connectionListener !== undefined) {
      this.on("connection", connectionListener);
    }
  }

  listen(target: ListenTcpOptions | string): this {
    if (typeof target === "string") {
      this.listenPath(target);
      return this;
    }
    const host = target.host ?? "127.0.0.1";
    const result = sys.listenTcp(host, target.port, target.backlog ?? 128);
    this.fd = result.fd;
    this.boundAddress = {
      address: result.address,
      port: result.port,
      family: result.address.includes(":") ? "IPv6" : "IPv4",
    };
    os.setReadHandler(this.fd, () => this.acceptPosix());
    return this;
  }

  address(): AddressInfo | string | null {
    return this.boundAddress;
  }

  close(callback?: () => void): void {
    if (this.closed) {
      callback?.();
      return;
    }
    this.closed = true;
    if (this.fd >= 0) {
      os.setReadHandler(this.fd, null);
      os.close(this.fd);
      this.fd = -1;
    }
    if (this.unixPath !== null) {
      try {
        const st = fs.lstatSync(this.unixPath);
        if (st.isSocket()) {
          fs.unlinkSync(this.unixPath);
        }
      } catch {
        // 文件可能已被移除。
      }
      this.unixPath = null;
    }
    if (this.pipeServer !== null) {
      const wakeFd = this.pipeServer.wakeFd;
      if (wakeFd >= 0) {
        os.setReadHandler(wakeFd, null);
      }
      for (const sock of [...this.pipeSockets]) {
        sock.destroy();
      }
      this.pipeSockets.clear();
      this.pipeServer.close();
      this.pipeServer = null;
    }
    this.emit("close");
    callback?.();
  }

  private listenPath(target: string): void {
    if (target.startsWith("\\\\.\\pipe\\")) {
      const srv = new npipe.NamedPipeServer(target);
      this.pipeServer = srv;
      this.boundAddress = target;
      os.setReadHandler(srv.wakeFd, () => this.onPipeWake());
      return;
    }
    const parent = path.dirname(target);
    if (parent !== "" && parent !== ".") {
      fs.mkdirSync(parent, { recursive: true, mode: 0o700 });
      try {
        fs.chmodSync(parent, 0o700);
      } catch {
        // 仅尽最大努力收紧父目录权限。
      }
    }
    // 仅清理遗留 Unix socket，绝不误删普通文件。
    try {
      const st = fs.lstatSync(target);
      if (st.isSocket()) {
        fs.unlinkSync(target);
      }
    } catch {
      // 路径不存在，正常监听。
    }
    this.fd = sys.listenUnix(target, 128);
    this.unixPath = target;
    this.boundAddress = target;
    os.setReadHandler(this.fd, () => this.acceptPosix());
  }

  private acceptPosix(): void {
    if (this.closed || this.fd < 0) {
      return;
    }
    for (;;) {
      let connFd: number | null;
      try {
        connFd = sys.accept(this.fd);
      } catch (error) {
        this.emit("error", error instanceof Error ? error : new Error(String(error)));
        return;
      }
      if (connFd === null) {
        return;
      }
      this.emit("connection", new PosixSocket(connFd));
      if (this.closed) {
        return;
      }
    }
  }

  private onPipeWake(): void {
    if (this.pipeServer === null) {
      return;
    }
    this.pipeServer.drainWake();
    for (const raw of this.pipeServer.takeAccepted()) {
      let sock: PipeSocket;
      sock = new PipeSocket(raw, () => {
        this.pipeSockets.delete(sock);
      });
      this.pipeSockets.add(sock);
      this.emit("connection", sock);
    }
    for (const sock of [...this.pipeSockets]) {
      sock._pump();
    }
  }
}

export function createServer(connectionListener?: (socket: Socket) => void): Server {
  return new Server(connectionListener);
}

export type ConnectOptions =
  | { host: string; port: number; timeout?: number; signal?: AbortSignal }
  | { path: string; timeout?: number; signal?: AbortSignal };

/** 非阻塞异步建连：支持 TCP 与 Unix socket、超时和 AbortSignal 取消。 */
export function connect(options: ConnectOptions): Promise<PosixSocket> {
  if (options.signal?.aborted === true) {
    return Promise.reject(new Error("connect aborted"));
  }
  let init: sys.ConnectResult;
  try {
    init =
      "path" in options
        ? sys.connectUnix(options.path)
        : sys.connectTcp(options.host, options.port);
  } catch (error) {
    return Promise.reject(error instanceof Error ? error : new Error(String(error)));
  }
  if (init.connected) {
    return Promise.resolve(new PosixSocket(init.fd));
  }

  return new Promise((resolve, reject) => {
    const fd = init.fd;
    let settled = false;
    let timerId: number | null = null;

    const cleanup = (): void => {
      os.setWriteHandler(fd, null);
      if (timerId !== null) {
        clearTimeout(timerId);
        timerId = null;
      }
      if (options.signal !== undefined) {
        options.signal.removeEventListener("abort", onAbort);
      }
    };

    const fail = (error: Error): void => {
      if (settled) {
        return;
      }
      settled = true;
      cleanup();
      os.close(fd);
      reject(error);
    };

    const onAbort = (): void => {
      fail(new Error("connect aborted"));
    };

    if (options.signal !== undefined) {
      options.signal.addEventListener("abort", onAbort, { once: true });
    }
    if (options.timeout !== undefined && options.timeout > 0) {
      timerId = setTimeout(() => {
        fail(new Error("connect timed out (ETIMEDOUT)"));
      }, options.timeout);
    }

    os.setWriteHandler(fd, () => {
      if (settled) {
        return;
      }
      let err = 0;
      try {
        err = sys.socketError(fd);
      } catch (error) {
        fail(error instanceof Error ? error : new Error(String(error)));
        return;
      }
      if (err !== 0) {
        fail(new Error(`connect failed: ${std.strerror(err)}`));
        return;
      }
      settled = true;
      cleanup();
      resolve(new PosixSocket(fd));
    });
  });
}

export default {
  PosixSocket,
  Server,
  createServer,
  connect,
  isIP,
  isLoopbackIP,
  splitHostPort,
  formatHostPort,
};
