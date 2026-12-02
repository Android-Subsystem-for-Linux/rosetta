// QuickJS-NG 内建模块、devtools 原生扩展与 Web/Node 全局类型声明。
// 所有原生签名与 native/*.cpp 及 quickjs-ng 0.16.2 的真实返回值严格对应。

declare module "devtools:sys" {
  export interface ListenTcpResult {
    fd: number;
    address: string;
    port: number;
  }
  export interface ConnectResult {
    fd: number;
    connected: boolean;
  }
  export function listenTcp(host: string, port: number, backlog?: number): ListenTcpResult;
  export function listenUnix(path: string, backlog?: number): number;
  export function accept(fd: number): number | null;
  export function connectTcp(host: string, port: number): ConnectResult;
  export function connectUnix(path: string): ConnectResult;
  export function socketError(fd: number): number;
  export function read(fd: number, maxBytes?: number): Uint8Array | null;
  export function write(fd: number, data: ArrayBufferView | ArrayBuffer): number;
  export function shutdownWrite(fd: number): void;
  export function shutdownBoth(fd: number): void;
  export function setNonblock(fd: number, enabled?: boolean): void;
  export function chmod(path: string, mode: number): void;
  export function randomBytes(count: number): Uint8Array;
  export function isWindows(): boolean;
  export function setExitCode(code: number): void;
  export function getExitCode(): number;
}

declare module "devtools:h2" {
  export type HeaderTuple = readonly [string, string];
  export type HeadersInput = ReadonlyArray<HeaderTuple>;
  export interface SessionOptions {
    maxConcurrentStreams?: number;
    initialStreamWindow?: number;
    initialConnWindow?: number;
  }
  export type RawH2Event =
    | {
        type: "headers";
        streamId: number;
        headers: [string, string][];
        endStream: boolean;
        isTrailers: boolean;
      }
    | { type: "data"; streamId: number; data: Uint8Array }
    | { type: "endStream"; streamId: number }
    | { type: "streamClose"; streamId: number; code: number }
    | { type: "goaway"; lastStreamId: number; code: number }
    | { type: "settingsAck" };

  export class Http2Session {
    constructor(isServer: boolean, options?: SessionOptions);
    recv(data: ArrayBufferView | ArrayBuffer): RawH2Event[];
    send(): Uint8Array | null;
    takeEvents(): RawH2Event[];
    submitRequest(headers: HeadersInput, endStream: boolean): number;
    submitResponse(streamId: number, headers: HeadersInput, endStream: boolean): void;
    submitData(streamId: number, data: ArrayBufferView | ArrayBuffer, endStream: boolean): boolean;
    submitTrailers(streamId: number, headers: HeadersInput): void;
    rstStream(streamId: number, errorCode?: number): void;
    goaway(errorCode?: number): void;
    wantsRead(): boolean;
    wantsWrite(): boolean;
    close(): void;
  }
}

declare module "devtools:npipe" {
  export class NamedPipeSocket {
    read(maxBytes?: number): Uint8Array | null;
    write(data: ArrayBufferView | ArrayBuffer): void;
    eof(): boolean;
    shutdownWrite(): void;
    close(): void;
  }
  export class NamedPipeServer {
    constructor(path: string);
    readonly wakeFd: number;
    takeAccepted(): NamedPipeSocket[];
    drainWake(): void;
    close(): void;
  }
}

declare module "std" {
  export interface StdFile {
    puts(text: string): void;
    printf(format: string, ...args: unknown[]): void;
    flush(): void;
    fileno(): number;
    close(): void;
    readAsString(maxBytes?: number): string;
  }
  export const out: StdFile;
  export const err: StdFile;
  export function exit(code?: number): never;
  export function getenv(name: string): string | undefined;
  export function getenviron(): Record<string, string>;
  export function setenv(name: string, value: string): void;
  export function unsetenv(name: string): void;
  export function strerror(errno: number): string;
}

declare module "os" {
  export interface ExecOptions {
    block?: boolean;
    usePath?: boolean;
    file?: string;
    cwd?: string;
    stdin?: number;
    stdout?: number;
    stderr?: number;
    env?: Record<string, string>;
  }
  export interface StatResult {
    dev: number;
    ino: number;
    mode: number;
    nlink: number;
    uid: number;
    gid: number;
    rdev: number;
    size: number;
    blocks: number;
    atime: number;
    mtime: number;
    ctime: number;
  }
  export const platform: string;
  export const O_RDONLY: number;
  export const O_WRONLY: number;
  export const O_RDWR: number;
  export const O_CREAT: number;
  export const O_EXCL: number;
  export const O_TRUNC: number;
  export const O_APPEND: number;
  export const S_IFMT: number;
  export const S_IFSOCK: number;
  export const S_IFREG: number;
  export const S_IFDIR: number;
  export const S_IFLNK: number;
  export const SIGINT: number;
  export const SIGTERM: number;
  export const SIGKILL: number;
  export const WNOHANG: number;

  export function open(path: string, flags: number, mode?: number): number;
  export function close(fd: number): number;
  export function read(fd: number, buffer: ArrayBuffer, offset: number, length: number): number;
  export function write(fd: number, buffer: ArrayBuffer, offset: number, length: number): number;
  export function stat(path: string): [StatResult | null, number];
  export function lstat(path: string): [StatResult | null, number];
  export function mkdir(path: string, mode?: number): number;
  export function readdir(path: string): [string[] | null, number];
  export function remove(path: string): number;
  export function getcwd(): [string | undefined, number];
  export function pipe(): [number, number] | null;
  export function exec(args: string[], options?: ExecOptions): number;
  export function waitpid(pid: number, options: number): [number, number];
  export function kill(pid: number, signal: number): number;
  export function signal(signal: number, handler: (() => void) | null): void;
  export function setReadHandler(fd: number, handler: (() => void) | null): void;
  export function setWriteHandler(fd: number, handler: (() => void) | null): void;
  export function sleep(ms: number): void;
  export function setTimeout(handler: () => void, delayMs: number): number;
  export function clearTimeout(id: number): void;
  export function setInterval(handler: () => void, delayMs: number): number;
  export function clearInterval(id: number): void;
  export function now(): number;
  export function getpid(): number;
  export function isatty(fd: number): boolean;
}

interface TextEncoder {
  encode(input?: string): Uint8Array;
}
declare const TextEncoder: {
  new (): TextEncoder;
};

interface TextDecoder {
  decode(input?: ArrayBufferView | ArrayBuffer): string;
}
declare const TextDecoder: {
  new (): TextDecoder;
};

interface AbortSignalEventListenerOptions {
  once?: boolean;
}

interface AbortSignal {
  readonly aborted: boolean;
  readonly reason: unknown;
  addEventListener(
    type: "abort",
    listener: () => void,
    options?: AbortSignalEventListenerOptions,
  ): void;
  removeEventListener(type: "abort", listener: () => void): void;
  throwIfAborted(): void;
}
declare const AbortSignal: {
  abort(reason?: unknown): AbortSignal;
  timeout(ms: number): AbortSignal;
  any(signals: readonly AbortSignal[]): AbortSignal;
};

interface AbortController {
  readonly signal: AbortSignal;
  abort(reason?: unknown): void;
}
declare const AbortController: {
  new (): AbortController;
};

declare function setTimeout(callback: () => void, ms?: number): number;
declare function clearTimeout(id: number): void;
declare function setInterval(callback: () => void, ms?: number): number;
declare function clearInterval(id: number): void;

declare const console: {
  log(...args: unknown[]): void;
  error(...args: unknown[]): void;
};
declare const performance: {
  now(): number;
};
declare const decodeURIComponent: (value: string) => string;
declare const scriptArgs: string[];
declare const __DEVTOOLS_REVISION__: string;
