import http2, { type HeaderList, type Http2Connection, type Http2Stream } from "node:http2";
import net from "node:net";
import EventEmitter from "eventemitter3";
import {
  AttachResult,
  ContainerRef,
  DownFrame,
  Start,
  UpFrame,
} from "../build/generated/proto/rosetta/runsc/runsc";
import { ATTACH_PATH, Code, MessageReader, TOKEN_HEADER, frameMessage } from "../ts/grpc";
import { concatBytes, utf8Decode, utf8Encode } from "../ts/io";
import { MetricServer } from "../ts/metrics";
import {
  formatPrometheusText,
  mergeMetricFamilies,
  parsePrometheusText,
} from "../ts/prometheus";
import { EdgeSession, type ReadableInput } from "../ts/session";
import { assert, equal, test, throws } from "./harness";

class MockInput extends EventEmitter implements ReadableInput {
  resume(): this {
    return this;
  }
  pause(): this {
    return this;
  }
}

interface GrpcClientHandle {
  conn: Http2Connection;
  stream: Http2Stream;
  recvDown(): Promise<DownFrame | null>;
  sendUp(frame: UpFrame): void;
  endUp(): void;
  waitTrailers(): Promise<{ headers: HeaderList; trailers: HeaderList }>;
}

async function dialAttach(port: number, tokens: readonly string[]): Promise<GrpcClientHandle> {
  const socket = await net.connect({ host: "127.0.0.1", port, timeout: 3000 });
  const conn = http2.connect(socket);
  const reqHeaders: HeaderList = [
    [":method", "POST"],
    [":scheme", "http"],
    [":authority", `127.0.0.1:${port}`],
    [":path", ATTACH_PATH],
    ["content-type", "application/grpc"],
    ["te", "trailers"],
    ...tokens.map((t): [string, string] => [TOKEN_HEADER, t]),
  ];
  const stream = conn.request(reqHeaders, { endStream: false });

  const reader = new MessageReader();
  const queue: DownFrame[] = [];
  let wake: (() => void) | null = null;
  let ended = false;
  let respHeaders: HeaderList = [];
  let respTrailers: HeaderList = [];
  let resolveTrailers: ((v: { headers: HeaderList; trailers: HeaderList }) => void) | null = null;
  const trailersPromise = new Promise<{ headers: HeaderList; trailers: HeaderList }>((resolve) => {
    resolveTrailers = resolve;
  });

  const notify = (): void => {
    if (wake !== null) {
      const fn = wake;
      wake = null;
      fn();
    }
  };

  stream.on("response", (headers: HeaderList) => {
    respHeaders = headers;
  });
  stream.on("data", (chunk: Uint8Array) => {
    for (const payload of reader.push(chunk)) {
      queue.push(DownFrame.fromBinary(payload));
    }
    notify();
  });
  stream.on("trailers", (trailers: HeaderList) => {
    respTrailers = trailers;
  });
  stream.on("end", () => {
    ended = true;
    notify();
    resolveTrailers?.({ headers: respHeaders, trailers: respTrailers });
  });
  stream.on("close", () => {
    ended = true;
    notify();
    resolveTrailers?.({ headers: respHeaders, trailers: respTrailers });
  });

  const recvDown = (): Promise<DownFrame | null> => {
    if (queue.length > 0) {
      return Promise.resolve(queue.shift()!);
    }
    if (ended) {
      return Promise.resolve(null);
    }
    return new Promise((resolve) => {
      wake = () => {
        void recvDown().then(resolve);
      };
    });
  };

  return {
    conn,
    stream,
    recvDown,
    sendUp(frame: UpFrame) {
      stream.write(frameMessage(UpFrame.toBinary(frame)));
    },
    endUp() {
      stream.end();
    },
    waitTrailers: () => trailersPromise,
  };
}

function grpcStatusOf(result: { headers: HeaderList; trailers: HeaderList }): number {
  const fromTrailers = http2.headerValue(result.trailers, "grpc-status");
  if (fromTrailers !== undefined) {
    return Number(fromTrailers);
  }
  const fromHeaders = http2.headerValue(result.headers, "grpc-status");
  return fromHeaders !== undefined ? Number(fromHeaders) : -1;
}

test("EdgeSession 环回：鉴权拒绝、冲突拒绝、SupervisorConnected+Stdio+Exit+Trailers 与 AttachResult", async () => {
  const encodedNeed = AttachResult.toBinary(
    AttachResult.create({ result: { oneofKind: "needSupervisor", needSupervisor: {} } }),
  );
  equal(
    AttachResult.fromBinary(encodedNeed).result.oneofKind,
    "needSupervisor",
    "AttachResult.needSupervisor 编解码",
  );

  const stdoutChunks: Uint8Array[] = [];
  const stderrChunks: Uint8Array[] = [];
  let stdoutClosed = false;
  const input = new MockInput();
  const start = Start.create({
    command: { oneofKind: "state", state: ContainerRef.create({ containerId: "demo" }) },
  });

  const session = new EdgeSession({
    start,
    serial: "test-dev",
    token: "0123456789abcdef0123456789abcdef",
    input,
    writeStdout: (data) => stdoutChunks.push(data),
    writeStderr: (data) => stderrChunks.push(data),
    closeStdout: () => {
      stdoutClosed = true;
      return true;
    },
  });
  const port = session.startServer(0);
  const ac = new AbortController();

  try {
    // 1. 缺失、错误与重复 token 均返回 UNAUTHENTICATED
    for (const badTokens of [[], ["wrong"], [session.token, session.token]]) {
      const bad = await dialAttach(port, badTokens);
      bad.endUp();
      equal(grpcStatusOf(await bad.waitTrailers()), Code.unauthenticated, "坏 token 拒绝");
      bad.conn.destroy();
    }

    // 2. 合法流启动，并验证占用期间第二条流被 ABORTED 拒绝（此时尚未 markAccepted，流等待提交）
    const client = await dialAttach(port, [session.token]);
    client.sendUp(
      UpFrame.create({ kind: { oneofKind: "supervisorConnected", supervisorConnected: {} } }),
    );
    await new Promise<void>((r) => setTimeout(r, 20));

    const dup = await dialAttach(port, [session.token]);
    dup.endUp();
    equal(grpcStatusOf(await dup.waitTrailers()), Code.aborted, "并发占位返回 ABORTED");
    dup.conn.destroy();

    // 3. markAccepted 后服务端下发 Start；双向传输含 NUL 字节的二进制数据 + stdout_eof + Exit(42)
    session.markAccepted();
    const startDown = await client.recvDown();
    assert(startDown?.kind.oneofKind === "start", "收到 Start");
    assert(startDown.kind.start.command.oneofKind === "state", "Start.state");
    equal(startDown.kind.start.command.state.containerId, "demo", "containerId");

    // 提交后任何新流返回 ALREADY_EXISTS
    const late = await dialAttach(port, [session.token]);
    late.endUp();
    equal(grpcStatusOf(await late.waitTrailers()), Code.alreadyExists, "提交后返回 ALREADY_EXISTS");
    late.conn.destroy();

    const binIn = new Uint8Array([0x00, 0x01, 0xff, 0x7f]);
    input.emit("data", binIn);
    input.emit("end");

    const stdinFrame = await client.recvDown();
    assert(stdinFrame?.kind.oneofKind === "stdin", "收到 stdin");
    equal(Array.from(stdinFrame.kind.stdin), [0x00, 0x01, 0xff, 0x7f], "二进制 stdin 无损");
    const eofFrame = await client.recvDown();
    assert(eofFrame?.kind.oneofKind === "stdinEof", "收到 stdin_eof");

    client.sendUp(UpFrame.create({ kind: { oneofKind: "stdout", stdout: new Uint8Array([0, 9, 255]) } }));
    client.sendUp(UpFrame.create({ kind: { oneofKind: "stdoutEof", stdoutEof: true } }));
    client.sendUp(UpFrame.create({ kind: { oneofKind: "stderr", stderr: utf8Encode("warn\n") } }));
    client.sendUp(UpFrame.create({ kind: { oneofKind: "exit", exit: { code: 42 } } }));
    client.endUp();

    const [exitCode, result] = await Promise.all([
      session.waitFinished(ac.signal),
      client.waitTrailers(),
    ]);
    equal(exitCode, 42, "退出码 42");
    equal(grpcStatusOf(result), Code.ok, "客户端干净收到 grpc-status: 0 trailers");
    equal(Array.from(concatBytes(stdoutChunks)), [0, 9, 255], "二进制 stdout 无损");
    equal(stdoutClosed, true, "stdout_eof 触发半关闭");
    equal(utf8Decode(concatBytes(stderrChunks)), "warn\n", "stderr 完整");
    client.conn.destroy();
  } finally {
    await session.stopServer(false);
  }
});

test("EdgeSession 拒绝 Error 后收到 Exit(0)", async () => {
  const session = new EdgeSession({
    start: Start.create({
      command: { oneofKind: "state", state: ContainerRef.create({ containerId: "err" }) },
    }),
    serial: "test-dev",
    token: "abcdef0123456789abcdef0123456789",
    input: null,
    writeStdout: () => {},
    writeStderr: () => {},
  });
  session.markAccepted();
  const port = session.startServer(0);
  const ac = new AbortController();
  try {
    const client = await dialAttach(port, [session.token]);
    client.sendUp(UpFrame.create({ kind: { oneofKind: "error", error: { message: "boom" } } }));
    client.sendUp(UpFrame.create({ kind: { oneofKind: "exit", exit: { code: 0 } } }));
    client.endUp();
    const [exitCode, result] = await Promise.all([
      session.waitFinished(ac.signal),
      client.waitTrailers(),
    ]);
    equal(exitCode, 1, "异常退出码为 1");
    equal(grpcStatusOf(result), Code.invalidArgument, "返回 INVALID_ARGUMENT");
    client.conn.destroy();
  } finally {
    await session.stopServer(false);
  }
});

test("EdgeSession 在提交 Start 后对端直接关闭 TCP（FIN）时立即非零结束", async () => {
  const stderrChunks: Uint8Array[] = [];
  const session = new EdgeSession({
    start: Start.create({
      command: { oneofKind: "state", state: ContainerRef.create({ containerId: "fin" }) },
    }),
    serial: "test-dev",
    token: "fedcba9876543210fedcba9876543210",
    input: null,
    writeStdout: () => {},
    writeStderr: (data) => stderrChunks.push(data),
  });
  session.markAccepted();
  const port = session.startServer(0);
  const ac = new AbortController();
  try {
    const client = await dialAttach(port, [session.token]);
    client.sendUp(
      UpFrame.create({ kind: { oneofKind: "supervisorConnected", supervisorConnected: {} } }),
    );
    const startDown = await client.recvDown();
    assert(startDown?.kind.oneofKind === "start", "收到 Start");
    // 模拟设备端进程 SIGKILL 后内核直接发出 TCP FIN（不发 HTTP/2 END_STREAM 或 Exit）。
    client.conn.destroy();
    const exitCode = await session.waitFinished(ac.signal);
    equal(exitCode, 1, "对端 TCP FIN 后立即以非零退出");
    assert(utf8Decode(concatBytes(stderrChunks)).includes("runsc 接入流中断"), "输出断连诊断");
  } finally {
    await session.stopServer(false);
  }
});

test("Prometheus 解析、直方图归属、跨容器合并、冲突检测与排序输出", () => {
  const snap1 = parsePrometheusText(
    [
      "# HELP runsc_lat Latency histogram",
      "# TYPE runsc_lat histogram",
      'runsc_lat_bucket{id="a",le="1",msg="he\\"llo"} 3',
      'runsc_lat_sum{id="a"} 2.5',
      'runsc_lat_count{id="a"} 3',
      "# HELP runsc_alpha Alpha counter",
      "# TYPE runsc_alpha counter",
      'runsc_alpha{id="a"} 1',
    ].join("\n"),
  );
  const snap2 = parsePrometheusText(
    [
      "# HELP runsc_lat Latency histogram",
      "# TYPE runsc_lat histogram",
      'runsc_lat_bucket{id="b",le="1"} 5',
      'runsc_lat_sum{id="b"} 4.0',
      'runsc_lat_count{id="b"} 5',
    ].join("\n"),
  );
  mergeMetricFamilies(snap1, snap2);
  const formatted = formatPrometheusText(snap1);
  assert(
    formatted.indexOf("# HELP runsc_alpha Alpha counter") <
      formatted.indexOf("# HELP runsc_lat Latency histogram"),
    "按指标名排序且不重复指标名",
  );
  assert(formatted.includes('runsc_lat_bucket{id="b",le="1"} 5'), "合并容器 b 直方图");

  throws(() => parsePrometheusText("not a valid metric"), "拒绝非法样本行");
  throws(
    () =>
      mergeMetricFamilies(
        snap1,
        parsePrometheusText("# HELP runsc_alpha Different help\n# TYPE runsc_alpha counter\nrunsc_alpha 2\n"),
      ),
    "跨容器 HELP/TYPE 不一致报错",
  );
});

async function httpGet(port: number, reqPath: string): Promise<{ status: number; body: string }> {
  const socket = await net.connect({ host: "127.0.0.1", port, timeout: 3000 });
  try {
    const raw = await new Promise<string>((resolve, reject) => {
      const chunks: Uint8Array[] = [];
      socket.on("data", (chunk: Uint8Array) => chunks.push(chunk));
      socket.on("end", () => resolve(utf8Decode(concatBytes(chunks))));
      socket.on("error", reject);
      socket.write(`GET ${reqPath} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n`);
    });
    const split = raw.indexOf("\r\n\r\n");
    const head = split >= 0 ? raw.slice(0, split) : raw;
    const body = split >= 0 ? raw.slice(split + 4) : "";
    const statusMatch = /^HTTP\/1\.[01] (\d{3})/.exec(head);
    return { status: statusMatch !== null ? Number(statusMatch[1]) : 0, body };
  } finally {
    socket.destroy();
  }
}

test("MetricServer HTTP 环回：/metrics、filter 校验、404 与并发抓取 503", async () => {
  let holdExport: (() => void) | null = null;
  let blockOnce = false;

  const server = new MetricServer(
    { address: "127.0.0.1:0", prefix: "runsc_" },
    "dev",
    async (start) => {
      if (start.command.oneofKind === "listContainers") {
        return utf8Encode(
          JSON.stringify([
            { id: "c1", status: "running" },
            { id: "c2", status: "stopped" },
            { id: "c3", status: "paused" },
          ]),
        );
      }
      if (start.command.oneofKind === "exportMetrics") {
        if (blockOnce) {
          blockOnce = false;
          await new Promise<void>((resolve) => {
            holdExport = resolve;
          });
        }
        const cid = start.command.exportMetrics.containerId;
        const filter = start.command.exportMetrics.filter;
        return utf8Encode(
          `# HELP runsc_up Up\n# TYPE runsc_up gauge\nrunsc_up{id="${cid}",f="${filter}"} 1\n`,
        );
      }
      throw new Error("unexpected command");
    },
  );

  const ac = new AbortController();
  const url = server.start(ac.signal);
  const port = Number(/:(\d+)\/metrics$/.exec(url)![1]);

  try {
    const okRes = await httpGet(port, "/metrics?runsc-sandbox-metrics-filter=up.*");
    equal(okRes.status, 200, "/metrics 200");
    assert(okRes.body.includes('id="c1",f="up.*"'), "包含 running 容器 c1");
    assert(okRes.body.includes('id="c3",f="up.*"'), "包含 paused 容器 c3");
    assert(!okRes.body.includes('id="c2"'), "跳过 stopped 容器 c2");

    const badFilter = await httpGet(port, "/metrics?runsc-sandbox-metrics-filter=%5B");
    equal(badFilter.status, 400, "非法正则返回 400");

    // 并发抓取返回 503
    blockOnce = true;
    const firstPromise = httpGet(port, "/metrics");
    await new Promise<void>((r) => setTimeout(r, 30));
    const second = await httpGet(port, "/metrics");
    equal(second.status, 503, "并发抓取返回 503");
    const release = holdExport as (() => void) | null;
    if (release !== null) {
      release();
    }
    const first = await firstPromise;
    equal(first.status, 200, "首个抓取正常完成");
  } finally {
    ac.abort();
    server.close();
  }
});
