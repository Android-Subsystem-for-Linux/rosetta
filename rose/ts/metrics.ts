import http, { type HttpServer, type IncomingMessage, type ServerResponse } from "node:http";
import net, { type AddressInfo } from "node:net";
import {
  ExportMetrics,
  ListContainers,
  ListContainers_Format,
  Start,
} from "../build/generated/proto/rosetta/runsc/runsc";
import { Device } from "./adb";
import { UsageError, concatBytes, messageOf, outLine, trimSpace, utf8Decode } from "./io";
import {
  formatPrometheusText,
  isValidExporterPrefix,
  mergeMetricFamilies,
  parsePrometheusText,
  type MetricFamilyMap,
} from "./prometheus";
import { EdgeSession } from "./session";

const PROMETHEUS_CONTENT_TYPE = "text/plain; version=0.0.4; charset=utf-8";
const SCRAPE_TIMEOUT_MS = 30_000;
const MAX_SCRAPE_CONCURRENCY = 4;

export interface MetricServerConfig {
  address: string;
  prefix: string;
}

export type MetricQueryFn = (start: Start, signal: AbortSignal) => Promise<Uint8Array>;

/** 解析期校验 --listen（须为回环 IP + 合法端口）与 --exporter-prefix，不合法抛 UsageError（退出码 2）。 */
export function validateMetricServerConfig(config: MetricServerConfig): {
  host: string;
  port: number;
} {
  const split = net.splitHostPort(config.address);
  if (split === null || !net.isLoopbackIP(split.host)) {
    throw new UsageError(
      `runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 "${config.address}"`,
    );
  }
  if (!/^\d+$/.test(split.portText)) {
    throw new UsageError(`runsc metric-server: 无效的监听端口 "${split.portText}"`);
  }
  const port = Number(split.portText);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new UsageError(`runsc metric-server: 无效的监听端口 "${split.portText}"`);
  }
  if (!isValidExporterPrefix(config.prefix)) {
    throw new UsageError(`runsc metric-server: 无效的指标前缀 "${config.prefix}"`);
  }
  return { host: split.host, port };
}

export class MetricServer {
  private readonly host: string;
  private readonly requestedPort: number;
  private readonly queryFn: MetricQueryFn;
  private server: HttpServer | null = null;
  private scraping = false;
  private boundUrl = "";

  constructor(
    private readonly config: MetricServerConfig,
    private readonly serial: string,
    queryFn?: MetricQueryFn,
  ) {
    const parsed = validateMetricServerConfig(config);
    this.host = parsed.host;
    this.requestedPort = parsed.port;
    this.queryFn = queryFn ?? ((start, signal) => this.defaultQuery(start, signal));
  }

  get url(): string {
    return this.boundUrl;
  }

  start(signal: AbortSignal): string {
    const srv = http.createServer((req, res) => this.handleRequest(req, res, signal));
    srv.listen({ host: this.host, port: this.requestedPort, backlog: 32 });
    const addr = srv.address() as AddressInfo;
    this.server = srv;
    this.boundUrl = `http://${net.formatHostPort(addr.address, addr.port)}/metrics`;
    return this.boundUrl;
  }

  close(): void {
    this.server?.close();
    this.server = null;
  }

  async run(signal: AbortSignal, writeUrl: (line: string) => void = outLine): Promise<number> {
    const url = this.start(signal);
    writeUrl(url);
    if (!signal.aborted) {
      await new Promise<void>((resolve) => {
        signal.addEventListener("abort", () => resolve(), { once: true });
      });
    }
    this.close();
    return 0;
  }

  private async handleRequest(
    req: IncomingMessage,
    res: ServerResponse,
    serverSignal: AbortSignal,
  ): Promise<void> {
    const queryIndex = req.url.indexOf("?");
    const pathname = queryIndex < 0 ? req.url : req.url.slice(0, queryIndex);
    if (pathname !== "/metrics" || req.method !== "GET") {
      res.writeHead(404, { "content-type": "text/plain; charset=utf-8" });
      res.end("not found\n");
      return;
    }

    let filter = "";
    if (queryIndex >= 0) {
      const rawFilter = extractQueryParam(req.url.slice(queryIndex + 1), "runsc-sandbox-metrics-filter");
      if (rawFilter === null) {
        // 未传过滤参数
      } else if (rawFilter.error) {
        res.writeHead(400, { "content-type": "text/plain; charset=utf-8" });
        res.end("invalid runsc-sandbox-metrics-filter\n");
        return;
      } else {
        filter = rawFilter.value;
      }
    }
    if (filter !== "") {
      try {
        new RegExp(filter);
      } catch {
        res.writeHead(400, { "content-type": "text/plain; charset=utf-8" });
        res.end("invalid runsc-sandbox-metrics-filter\n");
        return;
      }
    }

    if (this.scraping) {
      res.writeHead(503, { "content-type": "text/plain; charset=utf-8" });
      res.end("scrape already running\n");
      return;
    }
    this.scraping = true;
    const timeoutController = new AbortController();
    const scrapeTimer = setTimeout(() => {
      timeoutController.abort(new Error("scrape timed out"));
    }, SCRAPE_TIMEOUT_MS);
    const scrapeSignal = AbortSignal.any([serverSignal, req.signal, timeoutController.signal]);
    try {
      const text = await this.scrape(filter, scrapeSignal);
      res.writeHead(200, { "content-type": PROMETHEUS_CONTENT_TYPE });
      res.end(text);
    } catch (error) {
      res.writeHead(503, { "content-type": "text/plain; charset=utf-8" });
      res.end(messageOf(error) + "\n");
    } finally {
      clearTimeout(scrapeTimer);
      this.scraping = false;
    }
  }

  async scrape(filter: string, signal: AbortSignal): Promise<string> {
    const listStart = Start.create({
      command: {
        oneofKind: "listContainers",
        listContainers: ListContainers.create({ format: ListContainers_Format.JSON }),
      },
    });
    const listBytes = await this.queryFn(listStart, signal);
    let parsed: unknown;
    try {
      parsed = JSON.parse(utf8Decode(listBytes));
    } catch (error) {
      throw new Error(`runsc list: ${messageOf(error)}`);
    }
    if (!Array.isArray(parsed)) {
      throw new Error("runsc list: expected JSON array");
    }

    const targets: string[] = [];
    for (const item of parsed) {
      if (item === null || typeof item !== "object") {
        continue;
      }
      const record = item as Record<string, unknown>;
      const status = String(record["status"] ?? "");
      const id = String(record["id"] ?? "");
      if (id !== "" && (status === "running" || status === "paused")) {
        targets.push(id);
      }
    }

    const snapshots: MetricFamilyMap[] = new Array<MetricFamilyMap>(targets.length);
    const localCancel = new AbortController();
    const combinedSignal = AbortSignal.any([signal, localCancel.signal]);
    let nextIdx = 0;
    let firstError: Error | null = null;

    const workerCount = Math.min(MAX_SCRAPE_CONCURRENCY, targets.length);
    const workers: Promise<void>[] = [];
    for (let w = 0; w < workerCount; w += 1) {
      workers.push(
        (async () => {
          while (firstError === null && !combinedSignal.aborted) {
            const idx = nextIdx;
            nextIdx += 1;
            if (idx >= targets.length) {
              return;
            }
            const cid = targets[idx]!;
            const req = Start.create({
              command: {
                oneofKind: "exportMetrics",
                exportMetrics: ExportMetrics.create({
                  containerId: cid,
                  prefix: this.config.prefix,
                  filter,
                }),
              },
            });
            try {
              const raw = await this.queryFn(req, combinedSignal);
              snapshots[idx] = parsePrometheusText(utf8Decode(raw));
            } catch (error) {
              if (firstError === null) {
                firstError = new Error(`容器 "${cid}": ${messageOf(error)}`);
                localCancel.abort(firstError);
              }
              return;
            }
          }
        })(),
      );
    }
    await Promise.all(workers);
    if (firstError !== null) {
      throw firstError;
    }

    const merged: MetricFamilyMap = new Map();
    for (const snapshot of snapshots) {
      if (snapshot !== undefined) {
        mergeMetricFamilies(merged, snapshot);
      }
    }
    return formatPrometheusText(merged);
  }

  private async defaultQuery(start: Start, signal: AbortSignal): Promise<Uint8Array> {
    const outChunks: Uint8Array[] = [];
    const errChunks: Uint8Array[] = [];
    const session = new EdgeSession({
      start,
      serial: this.serial,
      input: null,
      writeStdout: (data) => outChunks.push(data),
      writeStderr: (data) => errChunks.push(data),
    });
    const code = await session.run(signal);
    if (code !== 0) {
      if (signal.aborted) {
        throw new Error("context canceled");
      }
      throw new Error(`设备查询失败 (exit ${code}): ${trimSpace(utf8Decode(concatBytes(errChunks)))}`);
    }
    return concatBytes(outChunks);
  }
}

export async function startMetricServer(
  config: MetricServerConfig,
  serial: string,
  signal: AbortSignal,
): Promise<number> {
  const device = new Device(serial);
  await device.resolve(signal);
  const server = new MetricServer(config, device.serial);
  return server.run(signal);
}

function extractQueryParam(
  query: string,
  name: string,
): { value: string; error: boolean } | null {
  for (const pair of query.split("&")) {
    if (pair === "") {
      continue;
    }
    const eq = pair.indexOf("=");
    const rawKey = eq < 0 ? pair : pair.slice(0, eq);
    if (rawKey !== name) {
      continue;
    }
    if (eq < 0) {
      return { value: "", error: false };
    }
    try {
      return { value: decodeURIComponent(pair.slice(eq + 1).replace(/\+/g, " ")), error: false };
    } catch {
      return { value: "", error: true };
    }
  }
  return null;
}
