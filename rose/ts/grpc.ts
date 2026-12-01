import http2, {
  type HeaderList,
  type Http2Server,
  type Http2Stream,
} from "node:http2";
import { type AddressInfo } from "node:net";
import { DownFrame, UpFrame } from "../build/generated/proto/rosetta/runsc/runsc";
import { concatBytes, messageOf, utf8Encode } from "./io";

export const ATTACH_PATH = "/rosetta.runsc.RunscEdge/Attach";
export const TOKEN_HEADER = "x-rosetta-token";
const MAX_GRPC_MESSAGE_BYTES = 32 * 1024 * 1024;

/** gRPC 规范状态码，只列出 RunscEdge 用到的取值。 */
export const Code = {
  ok: 0,
  cancelled: 1,
  invalidArgument: 3,
  alreadyExists: 6,
  aborted: 10,
  unimplemented: 12,
  internal: 13,
  unavailable: 14,
  unauthenticated: 16,
} as const;

export interface Status {
  code: number;
  message: string;
}

export function ok(): Status {
  return { code: Code.ok, message: "" };
}

export function failed(code: number, message: string): Status {
  return { code, message };
}

// grpc-message 只允许可打印 ASCII，其余按 %XX 转义（gRPC HTTP/2 协议 §6.1）。
export function encodeGrpcMessage(message: string): string {
  let out = "";
  for (const byte of utf8Encode(message)) {
    if (byte >= 0x20 && byte <= 0x7e && byte !== 0x25) {
      out += String.fromCharCode(byte);
    } else {
      out += "%" + byte.toString(16).toUpperCase().padStart(2, "0");
    }
  }
  return out;
}

// 一条 gRPC 消息 = 1 字节压缩标志 + 4 字节大端长度 + 负载。
export function frameMessage(payload: Uint8Array): Uint8Array {
  const framed = new Uint8Array(5 + payload.length);
  framed[0] = 0;
  new DataView(framed.buffer, framed.byteOffset, 5).setUint32(1, payload.length, false);
  framed.set(payload, 5);
  return framed;
}

/** 增量拆 gRPC 帧；校验非压缩标志和 32 MiB 上限。 */
export class MessageReader {
  private buffer: Uint8Array = new Uint8Array(0);

  push(chunk: Uint8Array): Uint8Array[] {
    if (chunk.length === 0) {
      return [];
    }
    this.buffer = this.buffer.length === 0 ? chunk : concatBytes([this.buffer, chunk]);
    const messages: Uint8Array[] = [];
    while (this.buffer.length >= 5) {
      const compressed = this.buffer[0]!;
      if (compressed !== 0) {
        throw new Error("compressed gRPC frames are not supported");
      }
      const view = new DataView(this.buffer.buffer, this.buffer.byteOffset, 5);
      const length = view.getUint32(1, false);
      if (length > MAX_GRPC_MESSAGE_BYTES) {
        throw new Error(`gRPC message exceeds maximum length (${length})`);
      }
      if (this.buffer.length < 5 + length) {
        break;
      }
      messages.push(this.buffer.slice(5, 5 + length));
      this.buffer = this.buffer.subarray(5 + length);
    }
    return messages;
  }

  get hasPartialBytes(): boolean {
    return this.buffer.length > 0;
  }
}

export interface RecvResult {
  frame: UpFrame | null;
  error: string;
}

/** 服务端一侧的 Attach 双向流：把 Http2Stream 变成可 await 的强类型帧队列。 */
export class AttachServerStream {
  readonly tokens: string[];
  readonly signal: AbortSignal;
  private readonly abortController = new AbortController();
  private readonly reader = new MessageReader();
  private readonly queue: UpFrame[] = [];
  private wake: (() => void) | null = null;
  private eof = false;
  private recvError = "";
  private headersSent = false;
  private finished = false;

  constructor(
    private readonly stream: Http2Stream,
    headers: HeaderList,
  ) {
    this.tokens = http2.headerValues(headers, TOKEN_HEADER);
    this.signal = this.abortController.signal;

    stream.on("data", (chunk: Uint8Array) => {
      if (this.recvError !== "") {
        return;
      }
      try {
        for (const payload of this.reader.push(chunk)) {
          this.queue.push(UpFrame.fromBinary(payload));
        }
      } catch (error) {
        this.recvError = messageOf(error);
        this.eof = true;
      }
      this.signalWaiter();
    });

    stream.on("end", () => {
      if (this.reader.hasPartialBytes && this.recvError === "") {
        this.recvError = "unexpected EOF";
      }
      this.eof = true;
      this.signalWaiter();
    });

    stream.on("close", (code: number) => {
      if (code !== 0 && this.recvError === "") {
        this.recvError = `stream reset: ${code}`;
      }
      this.eof = true;
      this.abortController.abort(new Error(this.recvError || "context canceled"));
      this.signalWaiter();
    });
  }

  get isCanceled(): boolean {
    return this.abortController.signal.aborted;
  }

  recv(): Promise<RecvResult> {
    if (this.queue.length > 0) {
      return Promise.resolve({ frame: this.queue.shift()!, error: "" });
    }
    if (this.eof) {
      const error =
        this.recvError !== ""
          ? this.recvError
          : this.isCanceled
            ? "context canceled"
            : "EOF";
      return Promise.resolve({ frame: null, error });
    }
    return new Promise((resolve) => {
      this.wake = () => {
        this.wake = null;
        void this.recv().then(resolve);
      };
    });
  }

  send(frame: DownFrame): boolean {
    if (this.finished || this.stream.closed) {
      return false;
    }
    this.ensureHeaders();
    return this.stream.write(frameMessage(DownFrame.toBinary(frame)));
  }

  finish(status: Status): void {
    if (this.finished) {
      return;
    }
    this.finished = true;
    const trailers: HeaderList = [["grpc-status", String(status.code)]];
    if (status.message !== "") {
      trailers.push(["grpc-message", encodeGrpcMessage(status.message)]);
    }
    try {
      if (this.headersSent) {
        this.stream.sendTrailers(trailers);
      } else {
        this.stream.respond(
          [
            [":status", "200"],
            ["content-type", "application/grpc"],
            ...trailers,
          ],
          { endStream: true },
        );
      }
    } catch {
      // 对端已提前断开时忽略 trailers 写入异常。
    }
  }

  private ensureHeaders(): void {
    if (this.headersSent) {
      return;
    }
    this.headersSent = true;
    this.stream.respond(
      [
        [":status", "200"],
        ["content-type", "application/grpc"],
      ],
      { endStream: false },
    );
  }

  private signalWaiter(): void {
    if (this.wake !== null) {
      this.wake();
    }
  }
}

export type AttachHandler = (stream: AttachServerStream) => Promise<Status>;

/** 最小 h2c gRPC 服务端：只服务 RunscEdge/Attach。 */
export class GrpcServer {
  private readonly server: Http2Server;
  private boundPort = 0;

  constructor(private readonly handler: AttachHandler) {
    this.server = http2.createServer((stream, headers) => {
      const method = http2.headerValue(headers, ":method");
      const reqPath = http2.headerValue(headers, ":path");
      if (method !== "POST" || reqPath !== ATTACH_PATH) {
        stream.respond(
          [
            [":status", "200"],
            ["content-type", "application/grpc"],
            ["grpc-status", String(Code.unimplemented)],
            ["grpc-message", encodeGrpcMessage("unknown method")],
          ],
          { endStream: true },
        );
        return;
      }
      const rpcStream = new AttachServerStream(stream, headers);
      void this.handler(rpcStream)
        .then((status) => {
          rpcStream.finish(status);
        })
        .catch((error: unknown) => {
          rpcStream.finish(failed(Code.internal, messageOf(error)));
        });
    });
  }

  start(port = 0): number {
    this.server.listen({ host: "127.0.0.1", port, backlog: 64 });
    const addr = this.server.address() as AddressInfo | null;
    this.boundPort = addr?.port ?? port;
    return this.boundPort;
  }

  get port(): number {
    return this.boundPort;
  }

  async stop(graceful = false): Promise<void> {
    await this.server.close(graceful);
  }
}
