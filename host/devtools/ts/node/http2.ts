import "./globals";
import * as h2 from "devtools:h2";
import EventEmitter from "eventemitter3";
import net, { type AddressInfo, type ListenTcpOptions, type Server, type Socket } from "./net";

export type HeaderTuple = readonly [string, string];
export type HeaderList = [string, string][];

export function headerValue(headers: ReadonlyArray<HeaderTuple>, name: string): string | undefined {
  for (const [key, value] of headers) {
    if (key === name) {
      return value;
    }
  }
  return undefined;
}

export function headerValues(headers: ReadonlyArray<HeaderTuple>, name: string): string[] {
  const out: string[] = [];
  for (const [key, value] of headers) {
    if (key === name) {
      out.push(value);
    }
  }
  return out;
}

/** 贴近 node:http2 的单条流对象；在订阅 data/resume 之前自动缓冲已到达的数据与结束事件，避免 await 间隙丢帧。 */
export class Http2Stream extends EventEmitter {
  private _closed = false;
  private _ended = false;
  private _writableEnded = false;
  private _rstCode = 0;
  private flowing = false;
  private headersReceived = false;
  private drainScheduled = false;
  private readonly bufferedChunks: Uint8Array[] = [];
  private pendingTrailers: HeaderList | null = null;
  private pendingEnd = false;
  private pendingCloseCode: number | null = null;

  constructor(
    private readonly session: Http2Connection,
    readonly id: number,
  ) {
    super();
  }

  get closed(): boolean {
    return this._closed;
  }

  get rstCode(): number {
    return this._rstCode;
  }

  override on<T extends EventEmitter.EventNames<string | symbol>>(
    event: T,
    fn: EventEmitter.EventListener<string | symbol, T>,
    context?: unknown,
  ): this {
    super.on(event, fn, context);
    if (event === "data") {
      this.resume();
    } else if (
      (event === "end" || event === "trailers" || event === "close") &&
      (this.pendingEnd || this.pendingTrailers !== null || this.pendingCloseCode !== null)
    ) {
      this.scheduleDrain();
    }
    return this;
  }

  override once<T extends EventEmitter.EventNames<string | symbol>>(
    event: T,
    fn: EventEmitter.EventListener<string | symbol, T>,
    context?: unknown,
  ): this {
    super.once(event, fn, context);
    if (event === "data") {
      this.resume();
    } else if (
      (event === "end" || event === "trailers" || event === "close") &&
      (this.pendingEnd || this.pendingTrailers !== null || this.pendingCloseCode !== null)
    ) {
      this.scheduleDrain();
    }
    return this;
  }

  resume(): this {
    if (!this.flowing) {
      this.flowing = true;
      if (
        this.bufferedChunks.length > 0 ||
        this.pendingTrailers !== null ||
        this.pendingEnd ||
        this.pendingCloseCode !== null
      ) {
        this.scheduleDrain();
      }
    }
    return this;
  }

  respond(headers: ReadonlyArray<HeaderTuple>, options?: { endStream?: boolean }): void {
    if (this._closed) {
      return;
    }
    const endStream = options?.endStream === true;
    if (endStream) {
      this._writableEnded = true;
    }
    this.session._submitResponse(this.id, headers, endStream);
  }

  write(data: Uint8Array): boolean {
    if (this._closed || this._writableEnded) {
      return false;
    }
    return this.session._submitData(this.id, data, false);
  }

  end(data?: Uint8Array): void {
    if (this._closed || this._writableEnded) {
      return;
    }
    this._writableEnded = true;
    this.session._submitData(this.id, data ?? new Uint8Array(0), true);
  }

  sendTrailers(headers: ReadonlyArray<HeaderTuple>): void {
    if (this._closed || this._writableEnded) {
      return;
    }
    this._writableEnded = true;
    this.session._submitTrailers(this.id, headers);
  }

  close(code = 0x8 /* CANCEL */): void {
    if (this._closed) {
      return;
    }
    this._closed = true;
    this._writableEnded = true;
    this.session._rstStream(this.id, code);
  }

  /** @internal */
  _onHeaders(headers: HeaderList, endStream: boolean, isTrailers: boolean): void {
    if (isTrailers) {
      if (this.flowing && this.bufferedChunks.length === 0) {
        this.emit("trailers", headers);
      } else {
        this.pendingTrailers = headers;
      }
    } else {
      this.headersReceived = true;
      this.emit("response", headers, { endStream });
    }
    if (endStream) {
      this._onEndStream();
    }
  }

  /** @internal */
  _onData(chunk: Uint8Array): void {
    if (this.flowing && this.bufferedChunks.length === 0) {
      this.emit("data", chunk);
      return;
    }
    this.bufferedChunks.push(chunk);
  }

  /** @internal */
  _onEndStream(): void {
    if (this._ended) {
      return;
    }
    if (this.flowing && this.bufferedChunks.length === 0) {
      this.flushTrailersAndEnd();
      return;
    }
    this.pendingEnd = true;
  }

  /** @internal */
  _onClose(code: number): void {
    if (this._closed) {
      return;
    }
    this._rstCode = code;
    if (this.headersReceived && (!this.flowing || this.bufferedChunks.length > 0)) {
      this.pendingEnd = true;
      this.pendingCloseCode = code;
      return;
    }
    this._closed = true;
    if (!this._ended) {
      this.flushTrailersAndEnd();
    }
    this.emit("close", code);
  }

  private flushTrailersAndEnd(): void {
    if (this.pendingTrailers !== null) {
      const trailers = this.pendingTrailers;
      this.pendingTrailers = null;
      this.emit("trailers", trailers);
    }
    if (!this._ended) {
      this._ended = true;
      this.pendingEnd = false;
      this.emit("end");
    }
  }

  private scheduleDrain(): void {
    if (this.drainScheduled) {
      return;
    }
    this.drainScheduled = true;
    void Promise.resolve().then(() => {
      this.drainScheduled = false;
      if (this.flowing) {
        while (this.bufferedChunks.length > 0) {
          this.emit("data", this.bufferedChunks.shift()!);
        }
      }
      if (this.bufferedChunks.length === 0) {
        if (this.pendingTrailers !== null) {
          const trailers = this.pendingTrailers;
          this.pendingTrailers = null;
          this.emit("trailers", trailers);
        }
        if (this.pendingEnd && !this._ended) {
          this._ended = true;
          this.pendingEnd = false;
          this.emit("end");
        }
        if (this.pendingCloseCode !== null) {
          const code = this.pendingCloseCode;
          this.pendingCloseCode = null;
          if (!this._closed) {
            this._closed = true;
            this.emit("close", code);
          }
        }
      }
    });
  }
}

/** 贴近 node:http2 的连接会话对象：组合 Socket 与 nghttp2 Http2Session。 */
export class Http2Connection extends EventEmitter {
  private readonly raw: h2.Http2Session;
  private readonly streams = new Map<number, Http2Stream>();
  private _closed = false;
  private _closing = false;
  private readonly closeWaiters: (() => void)[] = [];

  constructor(
    private readonly socket: Socket,
    private readonly isServer: boolean,
    options?: h2.SessionOptions,
  ) {
    super();
    this.raw = new h2.Http2Session(isServer, options);

    socket.on("data", (chunk: Uint8Array) => this.onSocketData(chunk));
    socket.on("drain", () => {
      this.flush();
      this.maybeFinishGracefulClose();
    });
    socket.on("end", () => {
      this.flush();
      if (!this.isServer || this.streams.size === 0) {
        this.destroy();
      }
    });
    socket.on("error", (err: Error) => {
      this.emit("error", err);
      this.destroy();
    });
    socket.on("close", () => {
      this.finalizeClosed();
    });

    this.flush();
  }

  get closed(): boolean {
    return this._closed;
  }

  get destroyed(): boolean {
    return this._closed;
  }

  request(headers: ReadonlyArray<HeaderTuple>, options?: { endStream?: boolean }): Http2Stream {
    if (this._closed || this._closing) {
      throw new Error("HTTP/2 session is closed");
    }
    const endStream = options?.endStream === true;
    const id = this.raw.submitRequest(headers, endStream);
    const stream = new Http2Stream(this, id);
    this.streams.set(id, stream);
    this.flush();
    return stream;
  }

  goaway(code = 0): void {
    if (this._closed) {
      return;
    }
    this.raw.goaway(code);
    this.flush();
  }

  /** 优雅关闭：发送 GOAWAY，等现有流结束且底层 socket 写空后再销毁连接。 */
  close(callback?: () => void): Promise<void> {
    if (this._closed) {
      callback?.();
      return Promise.resolve();
    }
    if (!this._closing) {
      this._closing = true;
      try {
        this.raw.goaway(0);
        this.flush();
      } catch {
        this.destroy();
      }
      this.maybeFinishGracefulClose();
    }
    return new Promise((resolve) => {
      const done = (): void => {
        callback?.();
        resolve();
      };
      if (this._closed) {
        done();
        return;
      }
      this.closeWaiters.push(done);
    });
  }

  destroy(): void {
    if (this._closed) {
      return;
    }
    this.finalizeClosed();
    this.socket.destroy();
  }

  /** @internal */
  _submitResponse(
    streamId: number,
    headers: ReadonlyArray<HeaderTuple>,
    endStream: boolean,
  ): void {
    if (this._closed) {
      return;
    }
    this.raw.submitResponse(streamId, headers, endStream);
    this.flush();
    this.maybeFinishGracefulClose();
  }

  /** @internal */
  _submitData(streamId: number, data: Uint8Array, endStream: boolean): boolean {
    if (this._closed) {
      return false;
    }
    const ok = this.raw.submitData(streamId, data, endStream);
    this.flush();
    this.maybeFinishGracefulClose();
    return ok;
  }

  /** @internal */
  _submitTrailers(streamId: number, headers: ReadonlyArray<HeaderTuple>): void {
    if (this._closed) {
      return;
    }
    this.raw.submitTrailers(streamId, headers);
    this.flush();
    this.maybeFinishGracefulClose();
  }

  /** @internal */
  _rstStream(streamId: number, code: number): void {
    if (this._closed) {
      return;
    }
    this.raw.rstStream(streamId, code);
    this.flush();
    this.maybeFinishGracefulClose();
  }

  private onSocketData(chunk: Uint8Array): void {
    if (this._closed) {
      return;
    }
    let events: h2.RawH2Event[];
    try {
      events = this.raw.recv(chunk);
    } catch (error) {
      this.emit("error", error instanceof Error ? error : new Error(String(error)));
      this.destroy();
      return;
    }
    for (const event of events) {
      if (this._closed) {
        return;
      }
      this.dispatch(event);
    }
    this.flush();
    this.maybeFinishGracefulClose();
  }

  private dispatch(event: h2.RawH2Event): void {
    switch (event.type) {
      case "headers": {
        if (this.isServer && !event.isTrailers && !this.streams.has(event.streamId)) {
          const stream = new Http2Stream(this, event.streamId);
          this.streams.set(event.streamId, stream);
          this.emit("stream", stream, event.headers, { endStream: event.endStream });
          if (event.endStream) {
            stream._onEndStream();
          }
          return;
        }
        const stream = this.streams.get(event.streamId);
        if (stream !== undefined) {
          stream._onHeaders(event.headers, event.endStream, event.isTrailers);
        }
        return;
      }
      case "data": {
        const stream = this.streams.get(event.streamId);
        stream?._onData(event.data);
        return;
      }
      case "endStream": {
        const stream = this.streams.get(event.streamId);
        stream?._onEndStream();
        return;
      }
      case "streamClose": {
        const stream = this.streams.get(event.streamId);
        if (stream !== undefined) {
          this.streams.delete(event.streamId);
          stream._onClose(event.code);
        }
        return;
      }
      case "goaway":
        this.emit("goaway", event.code, event.lastStreamId);
        return;
      case "settingsAck":
        return;
    }
  }

  private flush(): void {
    if (this._closed) {
      return;
    }
    for (;;) {
      const out = this.raw.send();
      const events = this.raw.takeEvents();
      for (const event of events) {
        if (this._closed) {
          return;
        }
        this.dispatch(event);
      }
      if (out === null) {
        break;
      }
      const canContinue = this.socket.write(out);
      if (this._closed || !canContinue) {
        break;
      }
    }
  }

  private maybeFinishGracefulClose(): void {
    if (!this._closing || this._closed) {
      return;
    }
    if (this.streams.size === 0 && !this.raw.wantsWrite() && this.socket.writableLength === 0) {
      this.socket.end();
      this.destroy();
    }
  }

  private finalizeClosed(): void {
    if (this._closed) {
      return;
    }
    this._closed = true;
    this.raw.close();
    const active = [...this.streams.values()];
    this.streams.clear();
    for (const stream of active) {
      stream._onClose(0x8);
    }
    this.emit("close");
    for (const waiter of this.closeWaiters.splice(0)) {
      waiter();
    }
  }
}

export class Http2Server extends EventEmitter {
  private readonly tcpServer: Server;
  private readonly sessions = new Set<Http2Connection>();

  constructor(
    onStream?: (
      stream: Http2Stream,
      headers: HeaderList,
      flags: { endStream: boolean },
    ) => void,
  ) {
    super();
    if (onStream !== undefined) {
      this.on("stream", onStream);
    }
    this.tcpServer = net.createServer((socket) => {
      const session = new Http2Connection(socket, true);
      this.sessions.add(session);
      session.on("stream", (stream: Http2Stream, headers: HeaderList, flags: { endStream: boolean }) => {
        this.emit("stream", stream, headers, flags);
      });
      session.on("close", () => {
        this.sessions.delete(session);
      });
    });
  }

  listen(options: ListenTcpOptions): this {
    this.tcpServer.listen(options);
    return this;
  }

  address(): AddressInfo | string | null {
    return this.tcpServer.address();
  }

  /** graceful=true 时等待活动流和待发 trailers 写完再断开（上限 5s）；false 立即中断。 */
  async close(graceful = false): Promise<void> {
    this.tcpServer.close();
    const current = [...this.sessions];
    if (!graceful || current.length === 0) {
      for (const session of current) {
        session.destroy();
      }
      this.sessions.clear();
      return;
    }
    let timerId: number | null = null;
    try {
      await Promise.race([
        Promise.all(current.map((session) => session.close())),
        new Promise<void>((resolve) => {
          timerId = setTimeout(resolve, 5000);
        }),
      ]);
    } finally {
      if (timerId !== null) {
        clearTimeout(timerId);
      }
    }
    for (const session of [...this.sessions]) {
      session.destroy();
    }
    this.sessions.clear();
  }
}

export function createServer(
  onStream?: (stream: Http2Stream, headers: HeaderList, flags: { endStream: boolean }) => void,
): Http2Server {
  return new Http2Server(onStream);
}

export function connect(socket: Socket, options?: h2.SessionOptions): Http2Connection {
  return new Http2Connection(socket, false, options);
}

export default {
  Http2Stream,
  Http2Connection,
  Http2Server,
  createServer,
  connect,
  headerValue,
  headerValues,
};
