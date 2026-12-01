import * as h2 from "rose:h2";
import * as os from "os";
import * as sys from "rose:sys";

export type HeaderList = [string, string][];

export type H2Event =
  | { type: "headers"; streamId: number; headers: HeaderList; endStream: boolean }
  | { type: "data"; streamId: number; data: Uint8Array }
  | { type: "endStream"; streamId: number }
  | { type: "streamClose"; streamId: number; code: number }
  | { type: "goaway"; code: number }
  | { type: "settingsAck" };

export function headerValue(headers: HeaderList, name: string): string | undefined {
  for (const [key, value] of headers) {
    if (key === name) {
      return value;
    }
  }
  return undefined;
}

/** 一条 h2c 连接：读取驱动 nghttp2，写入按 fd 可用性排队。 */
export class H2Connection {
  private readonly session: number;
  private pending: Uint8Array | null = null;
  private writeArmed = false;
  private readClosed = false;
  private closed = false;

  constructor(
    private readonly fd: number,
    server: boolean,
    private readonly onEvent: (event: H2Event) => void,
    private readonly onClose: () => void = () => {},
  ) {
    this.session = server ? h2.server() : h2.client();
    os.setReadHandler(fd, () => this.pump());
    this.flush();
  }

  submitRequest(
    method: string,
    path: string,
    authority: string,
    headers: HeaderList,
    endStream: boolean,
  ): number {
    const id = h2.submitRequest(this.session, method, path, authority, headers, endStream);
    this.flush();
    return id;
  }

  submitResponse(streamId: number, headers: HeaderList, endStream: boolean): void {
    h2.submitResponse(this.session, streamId, headers, endStream);
    this.flush();
  }

  submitData(streamId: number, data: Uint8Array, endStream: boolean): void {
    h2.submitData(this.session, streamId, data, endStream);
    this.flush();
  }

  submitTrailers(streamId: number, headers: HeaderList): void {
    h2.submitTrailers(this.session, streamId, headers);
    this.flush();
  }

  reset(streamId: number, code?: number): void {
    h2.rst(this.session, streamId, code);
    this.flush();
  }

  wantsWrite(): boolean {
    return h2.wantsWrite(this.session);
  }

  close(): void {
    if (this.closed) {
      return;
    }
    this.closed = true;
    os.setReadHandler(this.fd, null);
    this.disarmWrite();
    h2.close(this.session);
    sys.close(this.fd);
    this.onClose();
  }

  private pump(): void {
    if (this.closed) {
      return;
    }
    for (;;) {
      let chunk: ArrayBuffer | null;
      try {
        chunk = sys.read(this.fd, 65536);
      } catch {
        this.close();
        return;
      }
      if (chunk === null) {
        break;
      }
      if (chunk.byteLength === 0) {
        this.finishInput();
        return;
      }
      h2.recv(this.session, new Uint8Array(chunk));
      this.drainEvents();
      if (this.closed) {
        return;
      }
      this.flush();
    }
  }

  private finishInput(): void {
    if (this.readClosed) {
      return;
    }
    this.readClosed = true;
    os.setReadHandler(this.fd, null);
    // 半关闭后仍要把 nghttp2 待发的帧（GOAWAY、RST）写完，再关连接。
    this.flush();
    if (this.pending === null) {
      this.close();
    }
  }

  private drainEvents(): void {
    const events = h2.takeEvents(this.session) as H2Event[];
    for (const event of events) {
      this.onEvent(event);
      if (this.closed) {
        return;
      }
    }
  }

  private flush(): void {
    if (this.closed) {
      return;
    }
    for (;;) {
      if (this.pending === null) {
        const next = h2.send(this.session);
        if (next === null) {
          this.disarmWrite();
          return;
        }
        this.pending = new Uint8Array(next);
      }
      const written = sys.write(this.fd, this.pending);
      if (written < 0) {
        this.armWrite();
        return;
      }
      if (written >= this.pending.length) {
        this.pending = null;
        continue;
      }
      this.pending = this.pending.subarray(written);
      this.armWrite();
      return;
    }
  }

  private armWrite(): void {
    if (this.writeArmed || this.closed) {
      return;
    }
    this.writeArmed = true;
    os.setWriteHandler(this.fd, () => {
      this.disarmWrite();
      this.flush();
      if (this.pending === null && this.readClosed) {
        this.close();
      }
    });
  }

  private disarmWrite(): void {
    if (!this.writeArmed) {
      return;
    }
    this.writeArmed = false;
    os.setWriteHandler(this.fd, null);
  }
}
