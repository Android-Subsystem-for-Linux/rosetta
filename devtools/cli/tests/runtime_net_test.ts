import childProcess from "node:child_process";
import fs from "node:fs";
import http2, { type HeaderList, type Http2Stream } from "node:http2";
import net, { type AddressInfo, type Socket } from "node:net";
import path from "node:path";
import process from "node:process";
import { H2ConnectPool } from "../ts/commands/docker";
import { concatBytes, utf8Decode, utf8Encode } from "../ts/io";
import { assert, equal, test, throws, withTempDir } from "./harness";

function readAllSocket(socket: Socket): Promise<Uint8Array> {
  return new Promise((resolve, reject) => {
    const chunks: Uint8Array[] = [];
    socket.on("data", (chunk: Uint8Array) => chunks.push(chunk));
    socket.on("end", () => resolve(concatBytes(chunks)));
    socket.on("error", reject);
  });
}

function readAllStream(stream: Http2Stream): Promise<Uint8Array> {
  return new Promise((resolve) => {
    const chunks: Uint8Array[] = [];
    stream.on("data", (chunk: Uint8Array) => chunks.push(chunk));
    stream.on("end", () => resolve(concatBytes(chunks)));
  });
}

test("TCP 环回传输 Uint8Array.subarray 只写出切片字节（DevToolsBytes 回归）", async () => {
  const server = net.createServer();
  server.listen({ host: "127.0.0.1", port: 0 });
  const addr = server.address() as AddressInfo;

  try {
    const received = new Promise<Uint8Array>((resolve, reject) => {
      server.once("connection", (socket: Socket) => {
        void readAllSocket(socket).then(
          (bytes) => {
            socket.destroy();
            resolve(bytes);
          },
          (err) => {
            socket.destroy();
            reject(err);
          },
        );
      });
    });

    const backing = utf8Encode("PREFIX__HELLO_SUBARRAY__SUFFIX");
    const slice = backing.subarray(8, 22); // "HELLO_SUBARRAY"
    const client = await net.connect({ host: "127.0.0.1", port: addr.port, timeout: 3000 });
    try {
      client.end(slice);
      const got = await received;
      equal(utf8Decode(got), "HELLO_SUBARRAY", "只收到切片内容，不越界读取底层 ArrayBuffer");
    } finally {
      client.destroy();
    }
  } finally {
    server.close();
  }
});

test("Unix socket 监听自动创建父目录、清理残留 socket 且不误删普通文件", async () => {
  if (process.platform === "win32") {
    return;
  }
  await withTempDir(async (dir) => {
    const sockPath = path.join(dir, "nested", "docker.sock");
    const srv = net.createServer((conn) => {
      conn.end("pong");
      conn.on("end", () => conn.destroy());
    });
    srv.listen(sockPath);
    try {
      const parentStat = fs.statSync(path.dirname(sockPath));
      equal(parentStat.mode & 0o777, 0o700, "父目录收紧为 0700");

      const client = await net.connect({ path: sockPath, timeout: 3000 });
      try {
        const data = await readAllSocket(client);
        equal(utf8Decode(data), "pong", "Unix socket 通信成功");
      } finally {
        client.destroy();
      }
    } finally {
      srv.close();
    }

    // 放置同名普通文件时必须拒绝覆盖，不能误删。
    const regularFile = path.join(dir, "not-a-socket");
    fs.writeFileSync(regularFile, "keep-me");
    throws(() => {
      const bad = net.createServer();
      bad.listen(regularFile);
    }, "拒绝绑定到已有普通文件");
    equal(fs.readFileSync(regularFile, "utf8"), "keep-me", "普通文件未被删除");
  });
});

test("child_process.execFile 非阻塞管道读取、mergeStderr 与超时取消", async () => {
  if (process.platform === "win32") {
    return;
  }
  const merged = await childProcess.execFile(
    "/bin/sh",
    ["-c", "printf 'out-line\\n'; printf 'err-line\\n' >&2"],
    { timeout: 5000, mergeStderr: true },
  );
  equal(merged.exitCode, 0, "exitCode");
  const mergedText = utf8Decode(merged.stdout);
  assert(mergedText.includes("out-line"), "包含 stdout");
  assert(mergedText.includes("err-line"), "mergeStderr 包含 stderr");

  const separated = await childProcess.execFile(
    "/bin/sh",
    ["-c", "printf 'only-out'; printf 'only-err' >&2"],
    { timeout: 5000, mergeStderr: false },
  );
  equal(utf8Decode(separated.stdout), "only-out", "分离 stdout");
  equal(utf8Decode(separated.stderr), "only-err", "分离 stderr");

  const timedOut = await childProcess.execFile("/bin/sh", ["-c", "sleep 5"], { timeout: 150 });
  equal(timedOut.timedOut, true, "超时触发 SIGKILL");

  const stdinNull = await childProcess.execFile("/bin/sh", ["-c", "cat"], { timeout: 2000 });
  equal(stdinNull.exitCode, 0, "子进程 stdin 重定向到 /dev/null 立即 EOF");
  equal(stdinNull.stdout.length, 0, "子进程 stdin 无残留数据");
});

test("poll 等待 socket 时收到 SIGINT 仍正常派发 JS 信号处理器", async () => {
  if (process.platform === "win32") {
    return;
  }
  const server = net.createServer();
  server.listen({ host: "127.0.0.1", port: 0 });
  let delivered = false;
  let handler: (() => void) | null = null;
  try {
    const gotSignal = new Promise<void>((resolve) => {
      handler = (): void => {
        delivered = true;
        resolve();
      };
      process.once("SIGINT", handler);
    });
    const killer = childProcess.execFile(
      "/bin/sh",
      ["-c", `sleep 0.1; kill -INT ${process.pid}`],
      { timeout: 5000 },
    );
    await gotSignal;
    const res = await killer;
    equal(delivered, true, "SIGINT 回调已执行");
    equal(res.exitCode, 0, "SIGINT 之后事件循环继续运行并完成后续异步任务");
  } finally {
    if (handler !== null) {
      process.off("SIGINT", handler);
    }
    server.close();
  }
});

test("H2ConnectPool 遵守 RFC 9113 §8.5 CONNECT 多路复用、半关闭与非 200 拒绝", async () => {
  const seenHeaders: HeaderList[] = [];
  const server = http2.createServer((stream, headers) => {
    seenHeaders.push(headers);
    const authority = http2.headerValue(headers, ":authority");
    if (authority === "deny:80") {
      stream.respond([[":status", "503"]], { endStream: false });
      stream.end(utf8Encode("dockerd unavailable"));
      return;
    }
    stream.respond([[":status", "200"]], { endStream: false });
    stream.on("data", (chunk: Uint8Array) => {
      stream.write(chunk);
    });
    stream.on("end", () => {
      stream.end();
    });
  });

  server.listen({ host: "127.0.0.1", port: 0 });
  const addr = server.address() as AddressInfo;
  const pool = new H2ConnectPool("127.0.0.1", addr.port);
  const ac = new AbortController();

  try {
    // 同一连接并行打开两条 CONNECT 流。
    const [a, b] = await Promise.all([
      pool.openConnect("docker:80", ac.signal),
      pool.openConnect("docker:80", ac.signal),
    ]);
    equal(a.status, 200, "stream A 200");
    equal(b.status, 200, "stream B 200");

    const readA = readAllStream(a.stream);
    const readB = readAllStream(b.stream);
    a.stream.write(utf8Encode("alpha-1:"));
    b.stream.write(utf8Encode("beta-1:"));
    a.stream.end(utf8Encode("alpha-2"));
    b.stream.end(utf8Encode("beta-2"));

    equal(utf8Decode(await readA), "alpha-1:alpha-2", "流 A 完整回显");
    equal(utf8Decode(await readB), "beta-1:beta-2", "流 B 完整回显");

    // 校验 CONNECT 请求头绝不携带 :scheme 或 :path。
    for (const hdrs of seenHeaders) {
      equal(http2.headerValue(hdrs, ":method"), "CONNECT", ":method");
      equal(http2.headerValue(hdrs, ":scheme"), undefined, "CONNECT 禁止 :scheme");
      equal(http2.headerValue(hdrs, ":path"), undefined, "CONNECT 禁止 :path");
    }

    // 非 200 响应携带可读错误体。
    const denied = await pool.openConnect("deny:80", ac.signal);
    equal(denied.status, 503, "拒绝状态码 503");
    const errBody = utf8Decode(await readAllStream(denied.stream));
    equal(errBody, "dockerd unavailable", "错误体");
  } finally {
    pool.closeAll();
    await server.close(false);
  }
});
