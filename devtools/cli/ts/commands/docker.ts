import childProcess from "node:child_process";
import http2, {
  type HeaderList,
  type Http2Connection,
  type Http2Stream,
} from "node:http2";
import net, { type Server, type Socket } from "node:net";
import path from "node:path";
import process from "node:process";
import { Device } from "../adb";
import { FlagSet, HelpSignal } from "../flags";
import {
  DevToolsError,
  UsageError,
  concatBytes,
  errLine,
  messageOf,
  out,
  outLine,
  trimSpace,
  utf8Decode,
} from "../io";

const TUNNEL_REMOTE = "localabstract:com.github.rosetta.app.docker";
const DOCKER_USAGE =
  "devtools docker [--socket <本机地址>] [--context <名字>]\n" +
  "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。\n" +
  "Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\\\.\\pipe\\rosetta-docker。";

export interface OpenConnectResult {
  stream: Http2Stream;
  status: number;
}

/** 复用单条 h2c 连接多路承载 Docker API 的 CONNECT 流；空闲断线时自动重连一次。 */
export class H2ConnectPool {
  private active: Http2Connection | null = null;
  private connecting: Promise<Http2Connection> | null = null;
  private closed = false;

  constructor(
    private readonly host: string,
    private readonly port: number,
  ) {}

  async openConnect(authority: string, signal: AbortSignal): Promise<OpenConnectResult> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      if (this.closed || signal.aborted) {
        throw new Error("cancelled");
      }
      const reused = this.active !== null && !this.active.closed;
      const conn = await this.acquireConnection(signal);

      try {
        return await this.openStreamOn(conn, authority, signal);
      } catch (error) {
        if (!reused || signal.aborted || this.closed) {
          throw error;
        }
        if (this.active === conn) {
          this.active = null;
        }
        conn.destroy();
      }
    }
    throw new Error("HTTP/2 CONNECT failed");
  }

  private async acquireConnection(signal: AbortSignal): Promise<Http2Connection> {
    if (this.active !== null && !this.active.closed) {
      return this.active;
    }
    if (this.connecting === null) {
      this.connecting = (async () => {
        const socket = await net.connect({
          host: this.host,
          port: this.port,
          timeout: 5000,
          signal,
        });
        const conn = http2.connect(socket);
        conn.on("close", () => {
          if (this.active === conn) {
            this.active = null;
          }
        });
        conn.on("error", () => {
          if (this.active === conn) {
            this.active = null;
          }
        });
        if (this.closed) {
          conn.destroy();
          throw new Error("cancelled");
        }
        this.active = conn;
        return conn;
      })().finally(() => {
        this.connecting = null;
      });
    }
    return this.connecting;
  }

  closeAll(): void {
    this.closed = true;
    const conn = this.active;
    this.active = null;
    conn?.destroy();
  }

  private openStreamOn(
    conn: Http2Connection,
    authority: string,
    signal: AbortSignal,
  ): Promise<OpenConnectResult> {
    // RFC 9113 §8.5：CONNECT 请求只能包含 :method 与 :authority，禁止携带 :scheme 和 :path。
    const stream = conn.request(
      [
        [":method", "CONNECT"],
        [":authority", authority],
      ],
      { endStream: false },
    );

    return new Promise((resolve, reject) => {
      let settled = false;
      const cleanup = (): void => {
        stream.off("response", onResponse);
        stream.off("close", onClose);
        signal.removeEventListener("abort", onAbort);
      };
      const onResponse = (headers: HeaderList): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        const status = Number(http2.headerValue(headers, ":status") ?? "0");
        resolve({ stream, status });
      };
      const onClose = (code: number): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        reject(
          new Error(
            code === 0
              ? "HTTP/2 stream closed before response headers"
              : `HTTP/2 stream reset with error code ${code}`,
          ),
        );
      };
      const onAbort = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        stream.close();
        reject(new Error("cancelled"));
      };
      stream.on("response", onResponse);
      stream.on("close", onClose);
      signal.addEventListener("abort", onAbort, { once: true });
    });
  }
}

export function defaultDockerSocket(): string {
  if (process.platform === "win32") {
    return "\\\\.\\pipe\\rosetta-docker";
  }
  const home = process.env["HOME"];
  if (home === undefined || home === "") {
    throw new DevToolsError("devtools docker: $HOME is not defined");
  }
  return path.join(home, ".rosetta", "docker.sock");
}

export function listenDockerLocal(address: string): { server: Server; endpoint: string } {
  if (process.platform === "win32") {
    if (!address.startsWith("\\\\.\\pipe\\")) {
      throw new DevToolsError(
        `Windows 上 --socket 须为命名管道 \\\\.\\pipe\\<名字>，收到 "${address}"`,
      );
    }
    const server = net.createServer().listen(address);
    const endpoint = "npipe:///" + address.replace(/\\/g, "/");
    return { server, endpoint };
  }
  const absPath = path.resolve(process.cwd(), address);
  const server = net.createServer().listen(absPath);
  return { server, endpoint: `unix://${absPath}` };
}

export async function runDocker(
  args: readonly string[],
  serial: string,
  signal: AbortSignal,
): Promise<number> {
  const defaultSock = defaultDockerSocket();
  const flags = new FlagSet("devtools docker", DOCKER_USAGE);
  flags.string("socket", defaultSock, "本机 `地址`：Unix socket 路径或 Windows 命名管道");
  flags.string("context", "rosetta", "指向该地址的 docker context `名字`");
  let rest: string[];
  try {
    rest = flags.parse(args);
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(flags.usageText());
      return 0;
    }
    throw error;
  }
  if (rest.length !== 0) {
    throw new UsageError(`devtools docker: 多余的参数 [${rest.join(" ")}]`);
  }
  const socketAddress = flags.getString("socket");
  const contextName = flags.getString("context");

  const device = new Device(serial);
  await device.resolve(signal);
  await device.startSupervisor(signal);
  const forwardPort = await device.forward(TUNNEL_REMOTE, signal);

  let local: { server: Server; endpoint: string };
  try {
    local = listenDockerLocal(socketAddress);
  } catch (error) {
    await safeRemoveForward(device, forwardPort);
    throw new DevToolsError(`devtools docker: ${messageOf(error)}`);
  }

  const pool = new H2ConnectPool("127.0.0.1", forwardPort);
  const activeSockets = new Set<Socket>();
  const activeTasks = new Set<Promise<void>>();

  try {
    await configureDockerContext(contextName, device.serial, local.endpoint, signal);
    outLine(`docker --context ${contextName} ...  或  export DOCKER_HOST=${local.endpoint}`);

    local.server.on("connection", (socket: Socket) => {
      activeSockets.add(socket);
      const task = relayDockerSocket(socket, pool, device, signal).finally(() => {
        activeSockets.delete(socket);
        activeTasks.delete(task);
      });
      activeTasks.add(task);
    });

    if (!signal.aborted) {
      await new Promise<void>((resolve) => {
        signal.addEventListener("abort", () => resolve(), { once: true });
      });
    }
    return 0;
  } finally {
    local.server.close();
    for (const sock of [...activeSockets]) {
      sock.destroy();
    }
    pool.closeAll();
    await Promise.allSettled([...activeTasks]);
    await safeRemoveForward(device, forwardPort);
  }
}

async function relayDockerSocket(
  localSocket: Socket,
  pool: H2ConnectPool,
  device: Device,
  parentSignal: AbortSignal,
): Promise<void> {
  // CONNECT 握手完成前暂停读取，避免客户端立即写入的请求在注册 data 监听前被丢弃。
  localSocket.pause();
  const connAbort = new AbortController();
  const combined = AbortSignal.any([parentSignal, connAbort.signal]);
  localSocket.on("close", () => connAbort.abort());

  let opened: OpenConnectResult;
  try {
    opened = await pool.openConnect("docker:80", combined);
  } catch (error) {
    localSocket.destroy();
    if (!parentSignal.aborted) {
      errLine(`devtools docker: ${messageOf(error)}`);
      // App 重装或停止后设备端无人监听；尝试拉起 Supervisor 供下一次请求恢复。
      try {
        await device.startSupervisor(parentSignal);
      } catch (startErr) {
        errLine(`devtools docker: ${messageOf(startErr)}`);
      }
    }
    return;
  }

  const { stream, status } = opened;
  if (status !== 200) {
    const body = await readErrorBody(stream, 4096, combined);
    stream.close();
    localSocket.destroy();
    if (!parentSignal.aborted) {
      errLine(`devtools docker: 设备拒绝隧道: ${status}: ${trimSpace(body)}`);
    }
    return;
  }

  await new Promise<void>((resolve) => {
    let done = false;
    const finish = (): void => {
      if (done) {
        return;
      }
      done = true;
      combined.removeEventListener("abort", onAbort);
      if (!stream.closed) {
        stream.close();
      }
      localSocket.destroy();
      resolve();
    };
    const onAbort = (): void => finish();
    combined.addEventListener("abort", onAbort, { once: true });

    localSocket.on("data", (chunk: Uint8Array) => {
      if (!stream.closed) {
        stream.write(chunk);
      }
    });
    localSocket.on("end", () => {
      if (!stream.closed) {
        stream.end();
      }
    });
    localSocket.on("error", () => finish());
    localSocket.on("close", () => finish());
    localSocket.resume();

    stream.on("data", (chunk: Uint8Array) => {
      if (!localSocket.destroyed) {
        localSocket.write(chunk);
      }
    });
    stream.on("end", () => {
      if (!localSocket.destroyed) {
        localSocket.end();
      }
    });
    stream.on("close", () => finish());
  });
}

function readErrorBody(
  stream: Http2Stream,
  limit: number,
  signal: AbortSignal,
): Promise<string> {
  return new Promise((resolve) => {
    const chunks: Uint8Array[] = [];
    let total = 0;
    let settled = false;
    const finish = (): void => {
      if (settled) {
        return;
      }
      settled = true;
      stream.off("data", onData);
      stream.off("end", finish);
      stream.off("close", finish);
      signal.removeEventListener("abort", finish);
      resolve(utf8Decode(concatBytes(chunks)));
    };
    const onData = (chunk: Uint8Array): void => {
      const remain = limit - total;
      if (remain <= 0) {
        finish();
        return;
      }
      const slice = chunk.length > remain ? chunk.subarray(0, remain) : chunk;
      chunks.push(slice);
      total += slice.length;
      if (total >= limit) {
        finish();
      }
    };
    stream.on("data", onData);
    stream.on("end", finish);
    stream.on("close", finish);
    signal.addEventListener("abort", finish, { once: true });
  });
}

async function configureDockerContext(
  name: string,
  serial: string,
  endpoint: string,
  signal: AbortSignal,
): Promise<void> {
  const inspect = await childProcess.execFile("docker", ["context", "inspect", name], {
    timeout: 10_000,
    signal,
    mergeStderr: true,
  });
  const action = inspect.spawnError === "" && inspect.exitCode === 0 ? "update" : "create";
  const result = await childProcess.execFile(
    "docker",
    [
      "context",
      action,
      name,
      "--description",
      `Rosetta on ${serial}`,
      "--docker",
      `host=${endpoint}`,
    ],
    { timeout: 10_000, signal, mergeStderr: true },
  );
  if (result.spawnError !== "" || result.timedOut || result.aborted || result.exitCode !== 0) {
    const reason =
      result.spawnError !== ""
        ? result.spawnError
        : result.aborted
          ? "context canceled"
          : result.timedOut
            ? "context deadline exceeded"
            : `exit status ${result.exitCode}`;
    throw new DevToolsError(
      `docker context ${action} ${name}: ${reason}: ${trimSpace(utf8Decode(result.stdout))}`,
    );
  }
}

async function safeRemoveForward(device: Device, port: number): Promise<void> {
  try {
    await device.removeForward(port);
  } catch (error) {
    errLine(`devtools docker: ${messageOf(error)}`);
  }
}
