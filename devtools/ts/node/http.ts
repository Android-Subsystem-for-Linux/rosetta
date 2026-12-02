import "./globals";
import EventEmitter from "eventemitter3";
import net, { type AddressInfo, type ListenTcpOptions, type Server, type Socket } from "./net";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const STATUS_TEXT: Record<number, string> = {
  200: "OK",
  400: "Bad Request",
  404: "Not Found",
  405: "Method Not Allowed",
  500: "Internal Server Error",
  503: "Service Unavailable",
};

export interface IncomingMessage {
  readonly method: string;
  readonly url: string;
  readonly headers: Record<string, string>;
  readonly signal: AbortSignal;
}

export class ServerResponse {
  private statusCode = 200;
  private readonly headers = new Map<string, string>();
  private finished = false;

  constructor(private readonly socket: Socket) {}

  setHeader(name: string, value: string): void {
    this.headers.set(name.toLowerCase(), value);
  }

  writeHead(status: number, headers?: Record<string, string>): this {
    this.statusCode = status;
    if (headers !== undefined) {
      for (const [key, value] of Object.entries(headers)) {
        this.setHeader(key, value);
      }
    }
    return this;
  }

  end(body?: string | Uint8Array): void {
    if (this.finished) {
      return;
    }
    this.finished = true;
    const payload =
      body === undefined
        ? new Uint8Array(0)
        : typeof body === "string"
          ? encoder.encode(body)
          : body;
    this.headers.set("content-length", String(payload.length));
    this.headers.set("connection", "close");
    const reason = STATUS_TEXT[this.statusCode] ?? "Error";
    let head = `HTTP/1.1 ${this.statusCode} ${reason}\r\n`;
    for (const [key, value] of this.headers) {
      head += `${key}: ${value}\r\n`;
    }
    head += "\r\n";
    this.socket.write(encoder.encode(head));
    if (payload.length > 0) {
      this.socket.write(payload);
    }
    this.socket.end();
  }
}

export type RequestListener = (req: IncomingMessage, res: ServerResponse) => void | Promise<void>;

export class HttpServer extends EventEmitter {
  private readonly tcpServer: Server;
  private readonly sockets = new Set<Socket>();

  constructor(private readonly listener: RequestListener) {
    super();
    this.tcpServer = net.createServer((socket) => {
      this.sockets.add(socket);
      socket.on("close", () => this.sockets.delete(socket));
      void this.handleSocket(socket);
    });
  }

  listen(options: ListenTcpOptions): this {
    this.tcpServer.listen(options);
    return this;
  }

  address(): AddressInfo | string | null {
    return this.tcpServer.address();
  }

  close(): void {
    this.tcpServer.close();
    for (const socket of [...this.sockets]) {
      socket.destroy();
    }
    this.sockets.clear();
  }

  private async handleSocket(socket: Socket): Promise<void> {
    const controller = new AbortController();
    socket.on("close", () => controller.abort());
    const parsed = await readHttpHead(socket, 5000);
    if (parsed === null) {
      socket.destroy();
      return;
    }
    const req: IncomingMessage = {
      method: parsed.method,
      url: parsed.url,
      headers: parsed.headers,
      signal: controller.signal,
    };
    const res = new ServerResponse(socket);
    try {
      await this.listener(req, res);
    } catch (error) {
      const text = error instanceof Error ? error.message : String(error);
      res.writeHead(500, { "content-type": "text/plain; charset=utf-8" });
      res.end(text + "\n");
    }
  }
}

function readHttpHead(
  socket: Socket,
  timeoutMs: number,
): Promise<{ method: string; url: string; headers: Record<string, string> } | null> {
  return new Promise((resolve) => {
    const chunks: Uint8Array[] = [];
    let total = 0;
    let settled = false;

    const finish = (
      result: { method: string; url: string; headers: Record<string, string> } | null,
    ): void => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      socket.off("data", onData);
      socket.off("end", onEnd);
      socket.off("close", onEnd);
      resolve(result);
    };

    const timer = setTimeout(() => finish(null), timeoutMs);

    const onEnd = (): void => finish(null);

    const onData = (chunk: Uint8Array): void => {
      chunks.push(chunk);
      total += chunk.length;
      if (total > 32768) {
        finish(null);
        return;
      }
      const merged = new Uint8Array(total);
      let pos = 0;
      for (const part of chunks) {
        merged.set(part, pos);
        pos += part.length;
      }
      const text = decoder.decode(merged);
      const sep = text.indexOf("\r\n\r\n");
      if (sep < 0) {
        return;
      }
      const lines = text.slice(0, sep).split("\r\n");
      const reqLine = (lines[0] ?? "").split(" ");
      if (reqLine.length < 2) {
        finish(null);
        return;
      }
      const headers: Record<string, string> = {};
      for (let i = 1; i < lines.length; i += 1) {
        const colon = lines[i]!.indexOf(":");
        if (colon > 0) {
          headers[lines[i]!.slice(0, colon).trim().toLowerCase()] = lines[i]!
            .slice(colon + 1)
            .trim();
        }
      }
      finish({ method: reqLine[0]!, url: reqLine[1]!, headers });
    };

    socket.on("data", onData);
    socket.on("end", onEnd);
    socket.on("close", onEnd);
  });
}

export function createServer(listener: RequestListener): HttpServer {
  return new HttpServer(listener);
}

export default { HttpServer, ServerResponse, createServer };
