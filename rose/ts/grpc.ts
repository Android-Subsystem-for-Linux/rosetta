import * as os from "os";
import * as sys from "rose:sys";
import { concat, messageOf, utf8 } from "./io";
import { decode, encode, type Message } from "./proto";
import { H2Connection, headerValue, type HeaderList, type H2Event } from "./h2";

export const ATTACH_PATH = "/rosetta.runsc.RunscEdge/Attach";
export const TOKEN_HEADER = "x-rosetta-token";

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
  for (const byte of utf8(message)) {
    if (byte >= 0x20 && byte <= 0x7e && byte !== 0x25) {
      out += String.fromCharCode(byte);
    } else {
      out += "%" + byte.toString(16).toUpperCase().padStart(2, "0");
    }
  }
  return out;
}

// 一条消息 = 1 字节压缩标志 + 4 字节大端长度 + 负载。
export function frameMessage(payload: Uint8Array): Uint8Array {
  const framed = new Uint8Array(5 + payload.length);
  framed[0] = 0;
  new DataView(framed.buffer, framed.byteOffset, 5).setUint32(1, payload.length, false);
  framed.set(payload, 5);
  return framed;
}

/** 增量拆 gRPC 消息；同一连接上多帧可能合并在一次 DATA 里。 */
export class MessageReader {
  private buffer: Uint8Array<ArrayBufferLike> = new Uint8Array(0);

  push(chunk: Uint8Array): Uint8Array[] {
    this.buffer = this.buffer.length === 0 ? chunk : concat([this.buffer, chunk]);
    const messages: Uint8Array[] = [];
    while (this.buffer.length >= 5) {
      const view = new DataView(this.buffer.buffer, this.buffer.byteOffset, 5);
      const length = view.getUint32(1, false);
      if (this.buffer.length < 5 + length) {
        break;
      }
      messages.push(this.buffer.slice(5, 5 + length));
      this.buffer = this.buffer.slice(5 + length);
    }
    return messages;
  }
}

/** 服务端一侧的 Attach 流：把 h2 事件变成可以 await 的帧队列。 */
export class AttachServerStream {
  readonly tokens: string[];
  private readonly reader = new MessageReader();
  private readonly queue: Message[] = [];
  private readonly cancelCallbacks: (() => void)[] = [];
  private wake: (() => void) | null = null;
  private eof = false;
  private canceled = false;
  private headersSent = false;
  private done = false;

  constructor(
    private readonly conn: H2Connection,
    readonly streamId: number,
    headers: HeaderList,
  ) {
    const token = headerValue(headers, TOKEN_HEADER);
    this.tokens = token === undefined ? [] : [token];
  }

  get isCanceled(): boolean {
    return this.canceled;
  }

  onCancel(callback: () => void): void {
    if (this.canceled) {
      callback();
      return;
    }
    this.cancelCallbacks.push(callback);
  }

  receive(event: H2Event): void {
    switch (event.type) {
      case "data": {
        for (const payload of this.reader.push(event.data)) {
          const frame = decode("rosetta.runsc.UpFrame", payload);
          this.queue.push(frame);
          this.signal();
        }
        break;
      }
      case "endStream":
        this.eof = true;
        this.signal();
        break;
      case "streamClose":
        this.canceled = true;
        this.eof = true;
        for (const callback of this.cancelCallbacks.splice(0)) {
          callback();
        }
        this.signal();
        break;
      default:
        break;
    }
  }

  recv(): Promise<Message | null> {
    if (this.queue.length > 0) {
      return Promise.resolve(this.queue.shift()!);
    }
    if (this.eof || this.canceled) {
      return Promise.resolve(null);
    }
    return new Promise((resolve) => {
      this.wake = () => {
        this.wake = null;
        resolve(this.recv());
      };
    });
  }

  send(frame: Message): boolean {
    if (this.canceled || this.done) {
      return false;
    }
    this.ensureHeaders();
    this.conn.submitData(this.streamId, frameMessage(encode("rosetta.runsc.DownFrame", frame)), false);
    return true;
  }

  finish(status: Status): void {
    if (this.done) {
      return;
    }
    this.done = true;
    const trailers: HeaderList = [["grpc-status", String(status.code)]];
    if (status.message !== "") {
      trailers.push(["grpc-message", encodeGrpcMessage(status.message)]);
    }
    try {
      if (this.headersSent) {
        this.conn.submitTrailers(this.streamId, trailers);
      } else {
        // 没有任何输出帧：把状态放进 HEADERS 一起结束流。
        this.conn.submitResponse(
          this.streamId,
          [["content-type", "application/grpc"], ...trailers],
          true,
        );
      }
    } catch {
      // 对端已断开时 nghttp2 会拒绝 trailers；会话由连接关闭事件收尾。
    }
    this.conn.closeAfterFlush();
  }

  private ensureHeaders(): void {
    if (this.headersSent) {
      return;
    }
    this.headersSent = true;
    this.conn.submitResponse(
      this.streamId,
      [
        [":status", "200"],
        ["content-type", "application/grpc"],
      ],
      false,
    );
  }

  private signal(): void {
    if (this.wake !== null) {
      this.wake();
    }
  }
}

type AttachHandler = (stream: AttachServerStream) => Promise<Status>;

/** 最小 h2c gRPC 服务端：只服务 RunscEdge/Attach。 */
export class GrpcServer {
  private listener = -1;
  private boundPort = 0;
  private readonly connections = new Set<H2Connection>();

  constructor(private readonly handler: AttachHandler) {}

  start(port = 0): number {
    const result = sys.listenTcp("127.0.0.1", port, 64);
    this.listener = result.fd;
    this.boundPort = result.port;
    os.setReadHandler(this.listener, () => this.accept());
    return this.boundPort;
  }

  get port(): number {
    return this.boundPort;
  }

  /** 停止接入新连接；已建立的连接直接关闭，调用方负责先等会话结束。 */
  stop(): void {
    if (this.listener >= 0) {
      os.setReadHandler(this.listener, null);
      sys.close(this.listener);
      this.listener = -1;
    }
    for (const conn of [...this.connections]) {
      conn.close();
    }
    this.connections.clear();
  }

  private accept(): void {
    for (;;) {
      const fd = sys.accept(this.listener);
      if (fd === null) {
        return;
      }
      // Attach 每条连接只承载一条流，把流状态放在连接作用域里最直接。
      let stream: AttachServerStream | null = null;
      let conn: H2Connection;
      conn = new H2Connection(
        fd,
        true,
        (event) => {
          if (event.type === "headers") {
            const method = headerValue(event.headers, ":method");
            const path = headerValue(event.headers, ":path");
            if (method !== "POST" || path !== ATTACH_PATH) {
              conn.submitResponse(
                event.streamId,
                [
                  [":status", "200"],
                  ["content-type", "application/grpc"],
                  ["grpc-status", String(Code.unimplemented)],
                  ["grpc-message", encodeGrpcMessage("unknown method")],
                ],
                true,
              );
              return;
            }
            stream = new AttachServerStream(conn, event.streamId, event.headers);
            const created = stream;
            void this.handler(created)
              .then((status) => created.finish(status))
              .catch((error: unknown) => {
                created.finish(failed(Code.internal, messageOf(error)));
              });
            return;
          }
          if (event.type === "settingsAck" || event.type === "goaway") {
            return;
          }
          if (stream !== null) {
            stream.receive(event);
          }
        },
        () => {
          this.connections.delete(conn);
          // 连接异常关闭时也要解除 handler 的 recv()，否则会话永远等不到结束。
          if (stream !== null) {
            stream.receive({ type: "streamClose", streamId: stream.streamId, code: 0 });
          }
        },
      );
      this.connections.add(conn);
    }
  }
}
