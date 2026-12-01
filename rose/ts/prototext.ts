import { ScalarType, type FieldInfo, type MessageType } from "@protobuf-ts/runtime";
import type { Message } from "./proto";

function fieldOf(type: MessageType<object>, name: string): FieldInfo | undefined {
  return type.fields.find((field) => field.name === name);
}

/** textproto（protobuf 文本格式）解析：服务于 sandboxexec --options。 */
export function parseTextProto(type: MessageType<object>, text: string): Message {
  const tokens = tokenize(text);
  let index = 0;

  const peek = (): string | undefined => tokens[index];
  const take = (): string => {
    const token = tokens[index];
    index += 1;
    return token!;
  };
  const expect = (value: string): void => {
    const token = take();
    if (token !== value) {
      throw new Error(`expected "${value}", got "${token}"`);
    }
  };

  const parseMessage = (current: MessageType<object>): Message => {
    const out: Message = {};
    for (;;) {
      const token = peek();
      if (token === undefined || token === "}") {
        return out;
      }
      const name = take();
      const field = fieldOf(current, name);
      if (field === undefined) {
        throw new Error(`unknown field "${name}" in ${current.typeName}`);
      }
      if (peek() === ":") {
        take();
      }
      if (field.kind === "message") {
        const open = take();
        if (open !== "{" && open !== "<") {
          throw new Error(`expected message for field "${name}"`);
        }
        const child = parseMessage(field.T() as MessageType<object>);
        expect(open === "{" ? "}" : ">");
        push(out, field, child);
        continue;
      }
      const raw = take();
      const value = raw.startsWith('"') || raw.startsWith("'") ? unescape(raw.slice(1, -1)) : raw;
      push(out, field, scalarOf(field, value));
    }
  };

  return parseMessage(type);
}

function push(target: Message, field: FieldInfo, value: unknown): void {
  if (field.repeat !== 0) {
    const list = (target[field.localName] as unknown[] | undefined) ?? [];
    list.push(value);
    target[field.localName] = list;
    return;
  }
  target[field.localName] = value;
}

function scalarOf(field: FieldInfo, raw: string): unknown {
  const info = field as unknown as { kind: string; T: unknown };
  const scalar = typeof info.T === "function" ? (info.T as () => unknown)() : info.T;
  if (info.kind === "enum") {
    const values = (scalar as { values: { name: string; number: number }[] }).values;
    const found = values.find((item) => item.name === raw);
    if (found === undefined) {
      throw new Error(`unknown enum value ${raw}`);
    }
    return found.number;
  }
  if (scalar === ScalarType.STRING) {
    return raw;
  }
  if (scalar === ScalarType.BOOL) {
    return raw === "true";
  }
  return Number(raw);
}

function unescape(text: string): string {
  return text.replace(/\\(.)/g, (_, ch: string) => {
    switch (ch) {
      case "n":
        return "\n";
      case "t":
        return "\t";
      case "r":
        return "\r";
      case "\\":
        return "\\";
      default:
        return ch;
    }
  });
}

function tokenize(text: string): string[] {
  const tokens: string[] = [];
  let index = 0;
  while (index < text.length) {
    const ch = text[index]!;
    if (ch === "#") {
      while (index < text.length && text[index] !== "\n") {
        index += 1;
      }
      continue;
    }
    if (/\s/.test(ch)) {
      index += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      let end = index + 1;
      while (end < text.length && text[end] !== ch) {
        end += text[end] === "\\" ? 2 : 1;
      }
      tokens.push(text.slice(index, end + 1));
      index = end + 1;
      continue;
    }
    if ("{}<>:;,[]".includes(ch)) {
      tokens.push(ch);
      index += 1;
      continue;
    }
    let end = index;
    while (end < text.length && !/[\s{}<>:;,=[\]"']/.test(text[end]!)) {
      end += 1;
    }
    tokens.push(text.slice(index, end));
    index = end;
  }
  return tokens;
}
