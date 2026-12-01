import * as os from "os";
import * as sys from "rose:sys";
import { decode, outLine, utf8 } from "./io";
import { currentCancel, runSessionWith } from "./commands/runsc";
import {
  formatPrometheusText,
  isValidExporterPrefix,
  mergeFamilies,
  parsePrometheusText,
  type Family,
} from "./prometheus";
import { decode as decodeProto } from "./proto";

const CONTENT_TYPE = "text/plain; version=0.0.4; charset=utf-8";
const SCRAPE_TIMEOUT_MS = 30000;

export interface MetricServerConfig {
  address: string;
  prefix: string;
}

/** metric-server：本机回环上的 /metrics，聚合每个运行中容器的导出。 */
export async function startMetricServer(
  config: MetricServerConfig,
  serial: string,
): Promise<number> {
  const { host, port } = splitAddress(config.address);
  if (!isLoopback(host)) {
    throw new Error(`runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 "${config.address}"`);
  }
  if (config.prefix !== "" && !isValidExporterPrefix(config.prefix)) {
    throw new Error(`runsc metric-server: 无效的指标前缀 "${config.prefix}"`);
  }
  const listener = sys.listenTcp(host, port, 32);
  outLine(`http://${host}:${listener.port}/metrics`);

  let scraping = false;
  os.setReadHandler(listener.fd, () => {
    for (;;) {
      const fd = sys.accept(listener.fd);
      if (fd === null) {
        return;
      }
      void handleConnection(fd, serial, config, () => scraping, (value) => {
        scraping = value;
      });
    }
  });

  await new Promise<void>((resolve) => currentCancel().onCancel(resolve));
  os.setReadHandler(listener.fd, null);
  sys.close(listener.fd);
  return 0;
}

async function handleConnection(
  fd: number,
  serial: string,
  config: MetricServerConfig,
  isScaping: () => boolean,
  setScraping: (value: boolean) => void,
): Promise<void> {
  try {
    const request = await readRequest(fd);
    if (request === null) {
      return;
    }
    const path = request.path.split("?")[0] ?? "";
    if (path !== "/metrics" || request.method !== "GET") {
      respond(fd, 404, "text/plain; charset=utf-8", "not found\n");
      return;
    }
    const filter = queryParam(request.path, "runsc-sandbox-metrics-filter") ?? "";
    if (filter !== "") {
      try {
        new RegExp(filter);
      } catch {
        respond(fd, 400, "text/plain; charset=utf-8", "invalid runsc-sandbox-metrics-filter\n");
        return;
      }
    }
    if (isScaping()) {
      respond(fd, 503, "text/plain; charset=utf-8", "scrape already running\n");
      return;
    }
    setScraping(true);
    try {
      const text = await scrape(serial, config.prefix, filter);
      respond(fd, 200, CONTENT_TYPE, text);
    } catch (error) {
      respond(fd, 503, "text/plain; charset=utf-8", messageOf(error) + "\n");
    } finally {
      setScraping(false);
    }
  } finally {
    os.setReadHandler(fd, null);
    sys.close(fd);
  }
}

async function scrape(serial: string, prefix: string, filter: string): Promise<string> {
  const listStart = { list_containers: { format: 2 } };
  const listOut: Uint8Array[] = [];
  const code = await runSessionWith(
    listStart,
    serial,
    (data) => listOut.push(data),
    () => {},
  );
  if (code !== 0) {
    throw new Error(`runsc list 退出码 ${code}`);
  }
  const listText = decode(concatBytes(listOut));
  let entries: unknown;
  try {
    entries = JSON.parse(listText);
  } catch {
    throw new Error("runsc list 输出不是 JSON");
  }
  if (!Array.isArray(entries)) {
    throw new Error("runsc list 输出不是数组");
  }

  const families: Family[] = [];
  for (const entry of entries as Record<string, unknown>[]) {
    const status = String(entry["status"] ?? "");
    const id = String(entry["id"] ?? "");
    if (id === "" || (status !== "running" && status !== "paused")) {
      continue;
    }
    const start = {
      export_metrics: { container_id: id, prefix, filter },
    };
    const chunks: Uint8Array[] = [];
    const scrapeCode = await runSessionWith(
      start,
      serial,
      (data) => chunks.push(data),
      () => {},
    );
    if (scrapeCode !== 0) {
      throw new Error(`容器 "${id}": 导出指标退出码 ${scrapeCode}`);
    }
    mergeFamilies(families, parsePrometheusText(decode(concatBytes(chunks))));
  }
  return formatPrometheusText(families);
}

function readRequest(fd: number): Promise<{ method: string; path: string } | null> {
  return new Promise((resolve) => {
    let buffer: Uint8Array<ArrayBufferLike> = new Uint8Array(0);
    const timer = os.setTimeout(() => {
      os.setReadHandler(fd, null);
      resolve(null);
    }, 5000);
    os.setReadHandler(fd, () => {
      const chunk = sys.read(fd, 8192);
      if (chunk === null) {
        return;
      }
      if (chunk.byteLength === 0) {
        os.setReadHandler(fd, null);
        os.clearTimeout(timer);
        resolve(null);
        return;
      }
      buffer = concatBytes([buffer, new Uint8Array(chunk)]);
      const text = decode(buffer);
      const end = text.indexOf("\r\n\r\n");
      if (end < 0 && text.length < 16384) {
        return;
      }
      os.setReadHandler(fd, null);
      os.clearTimeout(timer);
      const line = (end < 0 ? text : text.slice(0, end)).split("\r\n")[0] ?? "";
      const parts = line.split(" ");
      if (parts.length < 2) {
        resolve(null);
        return;
      }
      resolve({ method: parts[0]!, path: parts[1]! });
    });
  });
}

function respond(fd: number, status: number, contentType: string, body: string): void {
  const payload = utf8(body);
  const head = `HTTP/1.1 ${status} ${statusText(status)}\r\ncontent-type: ${contentType}\r\ncontent-length: ${payload.length}\r\nconnection: close\r\n\r\n`;
  writeAll(fd, utf8(head));
  writeAll(fd, payload);
}

function statusText(status: number): string {
  switch (status) {
    case 200:
      return "OK";
    case 400:
      return "Bad Request";
    case 404:
      return "Not Found";
    default:
      return "Service Unavailable";
  }
}

function writeAll(fd: number, data: Uint8Array): void {
  let offset = 0;
  while (offset < data.length) {
    const n = sys.write(fd, data.subarray(offset));
    if (n > 0) {
      offset += n;
      continue;
    }
    os.sleep(1);
  }
}

function splitAddress(address: string): { host: string; port: number } {
  if (address === "") {
    throw new Error('runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 ""');
  }
  const colon = address.lastIndexOf(":");
  if (colon < 0) {
    throw new Error(`runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 "${address}"`);
  }
  const host = address.slice(0, colon);
  const port = Number(address.slice(colon + 1));
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error(`runsc metric-server: 无效的监听端口 "${address.slice(colon + 1)}"`);
  }
  return { host, port };
}

function isLoopback(host: string): boolean {
  return host === "127.0.0.1" || host === "localhost" || host === "::1";
}

function queryParam(path: string, name: string): string | null {
  const index = path.indexOf("?");
  if (index < 0) {
    return null;
  }
  for (const pair of path.slice(index + 1).split("&")) {
    const equals = pair.indexOf("=");
    const key = equals < 0 ? pair : pair.slice(0, equals);
    if (key === name) {
      return equals < 0 ? "" : decodeURIComponent(pair.slice(equals + 1));
    }
  }
  return null;
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const part of parts) {
    total += part.length;
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    merged.set(part, offset);
    offset += part.length;
  }
  return merged;
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export { decodeProto, SCRAPE_TIMEOUT_MS };
