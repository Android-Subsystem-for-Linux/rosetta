// Prometheus 文本 exposition 解析、跨容器合并与格式化（与 gVisor / v2 C++ 校验口径一致）。

export interface MetricFamily {
  name: string;
  help: string;
  type: string;
  sampleLines: string[];
}

export type MetricFamilyMap = Map<string, MetricFamily>;

const EXPORTER_PREFIX = /^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$/;
const HISTOGRAM_SUFFIXES = ["_bucket", "_count", "_sum"] as const;

export function isValidExporterPrefix(prefix: string): boolean {
  return EXPORTER_PREFIX.test(prefix);
}

function trimLine(line: string): string {
  return line.replace(/^[ \t]+/, "").replace(/[ \t\r]+$/, "");
}

function isMetricFirstChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    (code >= 97 && code <= 122) ||
    (code >= 65 && code <= 90) ||
    ch === "_" ||
    ch === ":"
  );
}

function isMetricRestChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return isMetricFirstChar(ch) || (code >= 48 && code <= 57);
}

const PROM_FLOAT = /^[+-]?(?:(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?|[iI][nN][fF]|[nN][aA][nN])$/;
const PROM_INT = /^[+-]?\d+$/;

function validateSampleLine(line: string): boolean {
  if (line.length === 0 || !isMetricFirstChar(line[0]!)) {
    return false;
  }
  let i = 1;
  while (i < line.length && isMetricRestChar(line[i]!)) {
    i += 1;
  }
  if (i < line.length && line[i] === "{") {
    i += 1;
    let inQuotes = false;
    let escaped = false;
    let closed = false;
    while (i < line.length) {
      const c = line[i]!;
      i += 1;
      if (inQuotes) {
        if (escaped) {
          escaped = false;
        } else if (c === "\\") {
          escaped = true;
        } else if (c === '"') {
          inQuotes = false;
        }
      } else if (c === '"') {
        inQuotes = true;
      } else if (c === "}") {
        closed = true;
        break;
      }
    }
    if (inQuotes || !closed) {
      return false;
    }
  }
  if (i >= line.length || (line[i] !== " " && line[i] !== "\t")) {
    return false;
  }
  const rest = line.slice(i).trim();
  if (rest === "") {
    return false;
  }
  const fields = rest.split(/[ \t]+/);
  if (fields.length > 2 || !PROM_FLOAT.test(fields[0]!)) {
    return false;
  }
  if (fields.length === 2 && !PROM_INT.test(fields[1]!)) {
    return false;
  }
  return true;
}

function extractSampleFamily(line: string, families: MetricFamilyMap): string {
  let end = 0;
  while (end < line.length && line[end] !== "{" && line[end] !== " " && line[end] !== "\t") {
    end += 1;
  }
  const raw = line.slice(0, end);
  if (families.has(raw)) {
    return raw;
  }
  for (const suffix of HISTOGRAM_SUFFIXES) {
    if (raw.length > suffix.length && raw.endsWith(suffix)) {
      const base = raw.slice(0, -suffix.length);
      const fam = families.get(base);
      if (fam !== undefined && (fam.type === "histogram" || fam.type === "summary")) {
        return base;
      }
    }
  }
  return raw;
}

function getOrCreate(families: MetricFamilyMap, name: string): MetricFamily {
  let fam = families.get(name);
  if (fam === undefined) {
    fam = { name, help: "", type: "", sampleLines: [] };
    families.set(name, fam);
  }
  return fam;
}

/** 解析单个容器的 Prometheus 文本快照，保留 HELP/TYPE 与 histogram/summary 子序列归属。 */
export function parsePrometheusText(text: string): MetricFamilyMap {
  const families: MetricFamilyMap = new Map();
  const lines = text.split("\n");
  for (let idx = 0; idx < lines.length; idx += 1) {
    const lineNo = idx + 1;
    const line = trimLine(lines[idx]!);
    if (line === "") {
      continue;
    }
    if (line.startsWith("#")) {
      const rest = trimLine(line.slice(1));
      if (rest.startsWith("HELP") && (rest.length === 4 || rest[4] === " " || rest[4] === "\t")) {
        const body = trimLine(rest.slice(4));
        const sp = body.search(/[ \t]/);
        if (sp < 0) {
          throw new Error(`line ${lineNo}: malformed HELP`);
        }
        const name = body.slice(0, sp);
        const help = trimLine(body.slice(sp + 1));
        getOrCreate(families, name).help = help;
      } else if (
        rest.startsWith("TYPE") &&
        (rest.length === 4 || rest[4] === " " || rest[4] === "\t")
      ) {
        const body = trimLine(rest.slice(4));
        const sp = body.search(/[ \t]/);
        if (sp < 0) {
          throw new Error(`line ${lineNo}: malformed TYPE`);
        }
        const name = body.slice(0, sp);
        const type = trimLine(body.slice(sp + 1));
        getOrCreate(families, name).type = type;
      }
      continue;
    }
    if (!validateSampleLine(line)) {
      throw new Error(`line ${lineNo}: invalid metric sample: ${line}`);
    }
    const famName = extractSampleFamily(line, families);
    getOrCreate(families, famName).sampleLines.push(line);
  }
  return families;
}

/** 合并多个容器的指标家族；同名指标在不同容器中的 TYPE 或 HELP 不一致时报错。 */
export function mergeMetricFamilies(target: MetricFamilyMap, snapshot: MetricFamilyMap): void {
  for (const [name, incoming] of snapshot) {
    const existing = target.get(name);
    if (existing !== undefined) {
      if (existing.type !== incoming.type || existing.help !== incoming.help) {
        throw new Error(`指标 "${name}" 在不同容器中的定义不一致`);
      }
      existing.sampleLines.push(...incoming.sampleLines);
    } else {
      target.set(name, {
        name: incoming.name,
        help: incoming.help,
        type: incoming.type,
        sampleLines: [...incoming.sampleLines],
      });
    }
  }
}

/** 按指标名字典序输出标准 Prometheus 文本格式。 */
export function formatPrometheusText(families: MetricFamilyMap): string {
  const names = [...families.keys()].sort();
  const lines: string[] = [];
  for (const name of names) {
    const fam = families.get(name)!;
    if (fam.help !== "") {
      lines.push(`# HELP ${name} ${fam.help}`);
    }
    if (fam.type !== "") {
      lines.push(`# TYPE ${name} ${fam.type}`);
    }
    for (const sample of fam.sampleLines) {
      lines.push(sample);
    }
  }
  return lines.length === 0 ? "" : lines.join("\n") + "\n";
}
