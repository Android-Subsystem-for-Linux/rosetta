// QuickJS 宿主与 rose 原生扩展模块的类型声明。
// 只声明实际用到的部分；模块实现见 native/*.cpp。

declare module "rose:sys" {
  export interface ListenResult {
    fd: number;
    port: number;
  }
  export function listenTcp(host: string, port: number, backlog?: number): ListenResult;
  export function listenUnix(path: string, backlog?: number): number;
  export function accept(fd: number): number | null;
  export function connectTcp(host: string, port: number, timeoutMs?: number): number;
  export function connectUnix(path: string, timeoutMs?: number): number;
  export function read(fd: number, maxBytes: number): ArrayBuffer | null;
  export function write(fd: number, data: ArrayBufferView): number;
  export function close(fd: number): void;
  export function shutdownWrite(fd: number): void;
  export function setNonblock(fd: number): void;
  export function socketErrno(fd: number): number;
  export function now(): number;
  export function randomHex(bytes: number): string;
  export function errnoString(errno: number): string;
  export function unlink(path: string): void;
  export function readFile(path: string): ArrayBuffer;
  export function writeFile(path: string, data: ArrayBufferView, exclusive?: boolean): void;
  export function fileSize(path: string): number;
  export function isWindows(): boolean;
}

declare module "rose:h2" {
  export type Headers = ReadonlyArray<readonly [string, string]>;
  export function server(): number;
  export function client(): number;
  export function recv(session: number, data: ArrayBufferView): void;
  export function send(session: number): ArrayBuffer | null;
  export function takeEvents(session: number): unknown[];
  export function submitRequest(
    session: number,
    method: string,
    path: string,
    authority: string,
    headers: Headers,
    endStream: boolean,
  ): number;
  export function submitResponse(
    session: number,
    streamId: number,
    headers: Headers,
    endStream: boolean,
  ): void;
  export function submitData(
    session: number,
    streamId: number,
    data: ArrayBufferView,
    endStream: boolean,
  ): void;
  export function submitTrailers(session: number, streamId: number, headers: Headers): void;
  export function rst(session: number, streamId: number, code?: number): void;
  export function wantsRead(session: number): boolean;
  export function wantsWrite(session: number): boolean;
  export function close(session: number): void;
}

declare module "rose:npipe" {
  export interface PipeListener {
    wakeFd: number;
  }
  export function listen(path: string): PipeListener;
  export function takeAccepted(): number[];
  export function read(id: number, maxBytes: number): ArrayBuffer | null;
  export function write(id: number, data: ArrayBufferView): void;
  export function eof(id: number): boolean;
  export function close(id: number): void;
  export function shutdownWrite(id: number): void;
}

declare module "rose:proto-descriptor" {
  const descriptor: unknown;
  export default descriptor;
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
  export function setenv(name: string, value: string): void;
  export function loadFile(path: string): string | null;
  export function writeFile(path: string, data: string | ArrayBufferView): void;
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
    stderr?: number | number[];
    env?: Record<string, string>;
  }
  export function exec(args: string[], options?: ExecOptions): number;
  export function waitpid(pid: number, options: number): [number, number] | null;
  export function pipe(): number[];
  export function kill(pid: number, signal: number): number;
  export function signal(signal: number, handler: ((signal: number) => void) | null): void;
  export function setReadHandler(fd: number, handler: (() => void) | null): void;
  export function setWriteHandler(fd: number, handler: (() => void) | null): void;
  export function sleep(ms: number): void;
  export function sleepAsync(ms: number): Promise<void>;
  export function setTimeout(handler: () => void, delayMs: number): number;
  export function setInterval(handler: () => void, delayMs: number): number;
  export function clearTimeout(id: number): void;
  export function now(): number;
  export function getpid(): number;
  export function getcwd(): string;
  export function getenv(name: string): string | undefined;
  export function isatty(fd: number): boolean;
  export const WNOHANG: number;
  export const O_RDONLY: number;
  export const O_WRONLY: number;
  export const O_RDWR: number;
}

declare const console: {
  log(...args: unknown[]): void;
  error(...args: unknown[]): void;
};
declare const decodeURIComponent: (value: string) => string;

declare const scriptArgs: string[];
declare const __ROSE_REVISION__: string;
interface ArrayBufferConstructor {
  new (byteLength: number): ArrayBuffer;
}
