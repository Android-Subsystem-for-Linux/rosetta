import { UsageError } from "./io";

/** 请求帮助：调用方把用法打到 stdout 并以 0 退出。 */
export class HelpSignal extends Error {}

interface Option {
  name: string;
  isBool: boolean;
  description: string;
  value: boolean | string;
  variadic: boolean;
  values: string[];
}

// 与 Go flag 一致：只在位置参数之前解析选项，遇到 "--" 或第一个位置参数即停止。
export class FlagSet {
  private readonly options: Option[] = [];

  constructor(
    private readonly name: string,
    private readonly usage: string,
  ) {}

  bool(name: string, fallback: boolean, description: string): void {
    this.options.push({ name, isBool: true, description, value: fallback, variadic: false, values: [] });
  }

  string(name: string, fallback: string, description: string): void {
    this.options.push({ name, isBool: false, description, value: fallback, variadic: false, values: [] });
  }

  int(name: string, fallback: number, description: string): void {
    this.options.push({
      name, isBool: false, description, value: String(fallback), variadic: false, values: [],
    });
  }

  /** 可重复选项：每次出现都记一个值，用法与 Go flag 的 AddFunc 一致。 */
  variadic(name: string, description: string): void {
    this.options.push({ name, isBool: false, description, value: "", variadic: true, values: [] });
  }

  /** 按命令行顺序返回可重复选项的全部取值。 */
  getAll(name: string): readonly string[] {
    const option = this.find(name);
    if (option === undefined || !option.variadic) {
      throw new Error(`unknown repeated option ${name}`);
    }
    return option.values;
  }

  /** 解析完成后读取某个选项的最终取值。 */
  get(name: string): boolean | string {
    const option = this.find(name);
    if (option === undefined) {
      throw new Error(`unknown option ${name}`);
    }
    return option.value;
  }

  getString(name: string): string {
    return String(this.get(name));
  }

  getBool(name: string): boolean {
    return this.get(name) === true;
  }

  getInt(name: string): number {
    return Number(this.get(name));
  }

  usageText(): string {
    const lines = [`用法: ${this.usage}`, ""];
    for (const option of this.options) {
      const placeholder = option.isBool ? "" : " <值>";
      lines.push(`  -${option.name}${placeholder}`);
      lines.push(`    \t${option.description}`);
    }
    return lines.join("\n") + "\n";
  }

  /** 解析 args，返回位置参数；`--help` 抛 HelpSignal，非法输入抛 UsageError。 */
  parse(args: readonly string[]): string[] {
    const positional: string[] = [];
    let index = 0;
    while (index < args.length) {
      const token = args[index]!;
      if (token === "--") {
        positional.push(...args.slice(index + 1));
        return positional;
      }
      if (token.length < 2 || token[0] !== "-") {
        positional.push(...args.slice(index));
        return positional;
      }
      let body = token.slice(1);
      if (body.startsWith("-")) {
        body = body.slice(1);
      }
      if (body === "" || body === "h" || body === "help") {
        throw new HelpSignal();
      }
      const equals = body.indexOf("=");
      const name = equals < 0 ? body : body.slice(0, equals);
      const inlineValue = equals < 0 ? undefined : body.slice(equals + 1);
      const option = this.find(name);
      if (option === undefined) {
        throw new UsageError(`${this.name}: flag provided but not defined: -${name}`);
      }
      if (option.isBool) {
        if (inlineValue === undefined) {
          option.value = true;
        } else {
          const parsed = parseBool(inlineValue);
          if (parsed === undefined) {
            throw new UsageError(
              `${this.name}: invalid value "${inlineValue}" for flag -${name}: parse error`,
            );
          }
          option.value = parsed;
        }
        index += 1;
        continue;
      }
      let value: string;
      if (inlineValue !== undefined) {
        value = inlineValue;
        index += 1;
      } else {
        if (index + 1 >= args.length) {
          throw new UsageError(`${this.name}: flag needs an argument: -${name}`);
        }
        value = args[index + 1]!;
        index += 2;
      }
      option.value = value;
      if (option.variadic) {
        option.values.push(value);
      }
    }
    return positional;
  }

  private find(name: string): Option | undefined {
    return this.options.find((option) => option.name === name);
  }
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
