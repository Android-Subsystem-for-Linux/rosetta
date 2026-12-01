// Prometheus 文本格式：只处理 RunscEdge 导出的样本行，保留 HELP/TYPE 供合并后重排。

export interface Sample {
  name: string;
  labels: string;
  value: string;
}

export interface Family {
  help?: string;
  type?: string;
  samples: Sample[];
}

const SAMPLE = /^([a-zA-Z_:][a-zA-Z0-9_:]*)(\{[^}]*\})?\s+(.+)$/;

export function parsePrometheusText(text: string): Family[] {
  const families: Family[] = [];
  let current: Family | null = null;
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (trimmed === "") {
      continue;
    }
    if (trimmed.startsWith("# HELP ")) {
      current = { help: trimmed.slice(7), samples: [] };
      families.push(current);
      continue;
    }
    if (trimmed.startsWith("# TYPE ")) {
      const parts = trimmed.slice(7).split(" ");
      if (current !== null) {
        current.type = parts[parts.length - 1];
      }
      continue;
    }
    if (trimmed.startsWith("#")) {
      continue;
    }
    const match = SAMPLE.exec(trimmed);
    if (match === null) {
      throw new Error(`无法解析指标行: ${trimmed}`);
    }
    current = { samples: [] };
    families.push(current);
    current.samples.push({ name: match[1]!, labels: match[2] ?? "", value: match[3]! });
  }
  return families;
}

/** 合并多个容器的快照；同一 name+labels 出现两次视为冲突。 */
export function mergeFamilies(target: Family[], incoming: Family[]): void {
  for (const family of incoming) {
    for (const sample of family.samples) {
      const existing = target.find((entry) =>
        entry.samples.some((item) => item.name === sample.name && item.labels === sample.labels)
      );
      if (existing !== undefined) {
        throw new Error(`指标 ${sample.name}${sample.labels} 由多个容器提供`);
      }
      const slot = target.find((entry) => entry.samples.some((item) => item.name === sample.name));
      if (slot === undefined) {
        target.push({ help: family.help, type: family.type, samples: [sample] });
      } else {
        slot.samples.push(sample);
      }
    }
  }
}

export function formatPrometheusText(families: Family[]): string {
  const lines: string[] = [];
  for (const family of families) {
    if (family.samples.length === 0) {
      continue;
    }
    const name = family.samples[0]!.name;
    if (family.help !== undefined) {
      lines.push(`# HELP ${name} ${family.help}`);
    }
    if (family.type !== undefined) {
      lines.push(`# TYPE ${name} ${family.type}`);
    }
    for (const sample of family.samples) {
      lines.push(`${sample.name}${sample.labels} ${sample.value}`);
    }
  }
  return lines.join("\n") + (lines.length > 0 ? "\n" : "");
}

/** 指标名前缀：可空，或 [a-zA-Z_:][a-zA-Z0-9_:]*。 */
export function isValidExporterPrefix(prefix: string): boolean {
  return /^(?:[a-zA-Z_:][a-zA-Z0-9_:]*)?$/.test(prefix);
}
