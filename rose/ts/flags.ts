import { UsageError } from "./io";

/** 请求帮助：调用方把用法打到 stdout 并以 0 退出。 */
export class HelpSignal extends Error {}

interface Option {
  name: string;
  kind: "bool" | "string" | "int" | "variadic" | "func";
  description: string;
  defaultDisplay: string;
  value: boolean | string | number;
  values: string[];
  onValue?: (raw: string) => void;
}

// 与 Go flag 语义一致：支持单/双横杠、--opt=val、布尔 --flag=false，
// 只在第一个位置参数之前解析选项，遇到 "--" 或位置参数即停止，保持后续 guest 参数原样。
export class FlagSet {
  private readonly options: Option[] = [];

  constructor(
    private readonly name: string,
    private readonly usage: string,
  ) {}

  bool(name: string, fallback: boolean, description: string): void {
    this.options.push({
      name,
      kind: "bool",
      description,
      defaultDisplay: fallback ? "true" : "",
      value: fallback,
      values: [],
    });
  }

  string(name: string, fallback: string, description: string): void {
    this.options.push({
      name,
      kind: "string",
      description,
      defaultDisplay: fallback !== "" ? ` (default "${fallback}")` : "",
      value: fallback,
      values: [],
    });
  }

  int(name: string, fallback: number, description: string): void {
    this.options.push({
      name,
      kind: "int",
      description,
      defaultDisplay: fallback !== 0 ? ` (default ${fallback})` : "",
      value: fallback,
      values: [],
    });
  }

  /** 可重复选项：每次出现都按顺序记录。 */
  variadic(name: string, description: string): void {
    this.options.push({
      name,
      kind: "variadic",
      description,
      defaultDisplay: "",
      value: "",
      values: [],
    });
  }

  /** 自定义校验回调选项，与 Go flag.Func 语义一致。 */
  func(name: string, description: string, handler: (value: string) => void): void {
    this.options.push({
      name,
      kind: "func",
      description,
      defaultDisplay: "",
      value: "",
      values: [],
      onValue: handler,
    });
  }

  getString(name: string): string {
    return String(this.requireOption(name).value);
  }

  getBool(name: string): boolean {
    return this.requireOption(name).value === true;
  }

  getInt(name: string): number {
    return Number(this.requireOption(name).value);
  }

  getAll(name: string): readonly string[] {
    const option = this.requireOption(name);
    if (option.kind !== "variadic") {
      throw new Error(`option ${name} is not variadic`);
    }
    return option.values;
  }

  optionsText(): string {
    const lines: string[] = [];
    for (const option of this.options) {
      const { placeholder, text } = unquoteUsage(option);
      lines.push(`  -${option.name}${placeholder}`);
      lines.push(`    \t${text}${option.defaultDisplay}`);
    }
    return lines.length === 0 ? "" : lines.join("\n") + "\n";
  }

  usageText(): string {
    const opts = this.optionsText();
    return opts === "" ? `用法: ${this.usage}\n` : `用法: ${this.usage}\n${opts}`;
  }

  /** 解析 args，返回位置参数；`--help` 抛 HelpSignal，非法输入抛 UsageError。 */
  parse(args: readonly string[]): string[] {
    let index = 0;
    while (index < args.length) {
      const token = args[index]!;
      if (token === "--") {
        return args.slice(index + 1);
      }
      if (token.length < 2 || token[0] !== "-") {
        return args.slice(index);
      }
      let body = token.slice(1);
      if (body.startsWith("-")) {
        body = body.slice(1);
      }
      if (body === "" || body.startsWith("-") || body.startsWith("=")) {
        throw new UsageError(`${this.name}: bad flag syntax: ${token}`);
      }
      if (body === "h" || body === "help") {
        throw new HelpSignal();
      }
      const equals = body.indexOf("=");
      const flagName = equals < 0 ? body : body.slice(0, equals);
      const inlineValue = equals < 0 ? undefined : body.slice(equals + 1);
      const option = this.find(flagName);
      if (option === undefined) {
        throw new UsageError(`${this.name}: flag provided but not defined: -${flagName}`);
      }
      if (option.kind === "bool") {
        if (inlineValue === undefined) {
          option.value = true;
        } else {
          const parsed = parseBool(inlineValue);
          if (parsed === undefined) {
            throw new UsageError(
              `${this.name}: invalid boolean value "${inlineValue}" for -${flagName}: parse error`,
            );
          }
          option.value = parsed;
        }
        index += 1;
        continue;
      }

      let raw: string;
      if (inlineValue !== undefined) {
        raw = inlineValue;
        index += 1;
      } else {
        if (index + 1 >= args.length) {
          throw new UsageError(`${this.name}: flag needs an argument: -${flagName}`);
        }
        raw = args[index + 1]!;
        index += 2;
      }

      if (option.kind === "int") {
        if (!/^[+-]?\d+$/.test(raw)) {
          throw new UsageError(
            `${this.name}: invalid value "${raw}" for flag -${flagName}: parse error`,
          );
        }
        const parsed = Number(raw);
        if (!Number.isSafeInteger(parsed)) {
          throw new UsageError(
            `${this.name}: invalid value "${raw}" for flag -${flagName}: value out of range`,
          );
        }
        option.value = parsed;
      } else if (option.kind === "variadic") {
        option.value = raw;
        option.values.push(raw);
      } else if (option.kind === "func") {
        option.value = raw;
        try {
          option.onValue?.(raw);
        } catch (error) {
          const detail = error instanceof Error ? error.message : String(error);
          throw new UsageError(`${this.name}: invalid value "${raw}" for flag -${flagName}: ${detail}`);
        }
      } else {
        option.value = raw;
      }
    }
    return [];
  }

  private find(name: string): Option | undefined {
    return this.options.find((option) => option.name === name);
  }

  private requireOption(name: string): Option {
    const option = this.find(name);
    if (option === undefined) {
      throw new Error(`unknown option ${name}`);
    }
    return option;
  }
}

function unquoteUsage(option: Option): { placeholder: string; text: string } {
  const raw = option.description;
  const start = raw.indexOf("`");
  if (start >= 0) {
    const end = raw.indexOf("`", start + 1);
    if (end > start + 1) {
      const name = raw.slice(start + 1, end);
      const text = raw.slice(0, start) + name + raw.slice(end + 1);
      return { placeholder: option.kind === "bool" ? "" : ` ${name}`, text };
    }
  }
  return { placeholder: option.kind === "bool" ? "" : " <值>", text: raw };
}

function parseBool(raw: string): boolean | undefined {
  switch (raw) {
    case "1":
    case "t":
    case "T":
    case "true":
    case "TRUE":
    case "True":
      return true;
    case "0":
    case "f":
    case "F":
    case "false":
    case "FALSE":
    case "False":
      return false;
    default:
      return undefined;
  }
}
