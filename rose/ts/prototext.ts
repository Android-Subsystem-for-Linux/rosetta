import {
  LongType,
  RepeatType,
  ScalarType,
  type EnumInfo,
  type FieldInfo,
  type MessageType,
  type PartialMessage,
} from "@protobuf-ts/runtime";
import { utf8Encode } from "./io";

function fieldOf(type: MessageType<object>, name: string): FieldInfo | undefined {
  return type.fields.find((field) => field.name === name);
}

/**
 * 解析 Protobuf 文本格式（textproto），按 @protobuf-ts/runtime 的 MessageType 反射元数据
 * 生成强类型消息对象（完整支持 oneof、repeated、[列表]、嵌套消息、枚举前缀与未知字段拒绝）。
 */
export function parseTextProto<T extends object>(type: MessageType<T>, text: string): T {
  const tokens = tokenize(text);
  let index = 0;

  const peek = (): string | undefined => tokens[index];
  const take = (): string => {
    const token = tokens[index];
    if (token === undefined) {
      throw new Error("unexpected end of textproto");
    }
    index += 1;
    return token;
  };
  const expect = (expected: string): void => {
    const token = take();
    if (token !== expected) {
      throw new Error(`expected "${expected}", got "${token}"`);
    }
  };

  const readStringLiteral = (): string => {
    let out = "";
    let count = 0;
    for (;;) {
      const next = peek();
      if (next === undefined || (!next.startsWith('"') && !next.startsWith("'"))) {
        break;
      }
      take();
      out += unescapeString(next.slice(1, -1));
      count += 1;
    }
    if (count === 0) {
      throw new Error(`expected string literal, got "${peek() ?? "<eof>"}"`);
    }
    return out;
  };

  const readSingleValue = (field: FieldInfo): unknown => {
    if (field.kind === "message") {
      const open = take();
      if (open !== "{" && open !== "<") {
        throw new Error(`expected "{" or "<" for message field "${field.name}", got "${open}"`);
      }
      const close = open === "{" ? "}" : ">";
      const childType = field.T() as MessageType<object>;
      const child = parseMessage(childType, close);
      expect(close);
      return child;
    }
    if (field.kind === "scalar" && (field.T === ScalarType.STRING || field.T === ScalarType.BYTES)) {
      const literal = readStringLiteral();
      return field.T === ScalarType.BYTES ? utf8Encode(literal) : literal;
    }
    const raw = take();
    return parseScalarOrEnum(field, raw);
  };

  const parseMessage = (
    current: MessageType<object>,
    closingToken: string | undefined,
  ): Record<string, unknown> => {
    const partial: Record<string, unknown> = {};
    for (;;) {
      const token = peek();
      if (token === undefined || token === closingToken) {
        return current.create(partial as PartialMessage<object>) as unknown as Record<string, unknown>;
      }
      if (token === "," || token === ";") {
        take();
        continue;
      }
      const fieldName = take();
      const field = fieldOf(current, fieldName);
      if (field === undefined) {
        throw new Error(`unknown field "${fieldName}" in ${current.typeName}`);
      }
      if (peek() === ":") {
        take();
      } else if (field.kind !== "message") {
        throw new Error(`expected ":" after scalar field "${fieldName}"`);
      }

      if (field.repeat !== RepeatType.NO && peek() === "[") {
        take();
        while (peek() !== "]") {
          const item = readSingleValue(field);
          assignField(partial, field, item);
          if (peek() === ",") {
            take();
          } else {
            break;
          }
        }
        expect("]");
      } else {
        const value = readSingleValue(field);
        assignField(partial, field, value);
      }
      if (peek() === "," || peek() === ";") {
        take();
      }
    }
  };

  const result = parseMessage(type as unknown as MessageType<object>, undefined);
  if (index < tokens.length) {
    throw new Error(`unexpected token "${tokens[index]}"`);
  }
  return result as unknown as T;
}

function assignField(target: Record<string, unknown>, field: FieldInfo, value: unknown): void {
  if (field.oneof !== undefined) {
    target[field.oneof] = {
      oneofKind: field.localName,
      [field.localName]: value,
    };
    return;
  }
  if (field.repeat !== RepeatType.NO) {
    const list = (target[field.localName] as unknown[] | undefined) ?? [];
    list.push(value);
    target[field.localName] = list;
    return;
  }
  target[field.localName] = value;
}

function parseScalarOrEnum(field: FieldInfo, raw: string): unknown {
  if (field.kind === "enum") {
    return parseEnum(field.T(), raw);
  }
  if (field.kind !== "scalar") {
    throw new Error(`unsupported field kind "${field.kind}" for "${field.name}"`);
  }
  switch (field.T) {
    case ScalarType.BOOL:
      if (raw === "true" || raw === "1" || raw === "t" || raw === "True") {
        return true;
      }
      if (raw === "false" || raw === "0" || raw === "f" || raw === "False") {
        return false;
      }
      throw new Error(`invalid bool value "${raw}" for "${field.name}"`);
    case ScalarType.INT64:
    case ScalarType.UINT64:
    case ScalarType.SINT64:
    case ScalarType.FIXED64:
    case ScalarType.SFIXED64: {
      if (!/^[+-]?\d+$/.test(raw)) {
        throw new Error(`invalid 64-bit integer "${raw}" for "${field.name}"`);
      }
      const longType = field.L ?? LongType.BIGINT;
      if (longType === LongType.STRING) {
        return raw;
      }
      if (longType === LongType.NUMBER) {
        return Number(raw);
      }
      return BigInt(raw);
    }
    case ScalarType.INT32:
    case ScalarType.UINT32:
    case ScalarType.SINT32:
    case ScalarType.FIXED32:
    case ScalarType.SFIXED32: {
      if (!/^[+-]?\d+$/.test(raw)) {
        throw new Error(`invalid integer "${raw}" for "${field.name}"`);
      }
      const num = Number(raw);
      if (!Number.isInteger(num)) {
        throw new Error(`invalid integer "${raw}" for "${field.name}"`);
      }
      return num;
    }
    case ScalarType.FLOAT:
    case ScalarType.DOUBLE: {
      const num = Number(raw);
      if (Number.isNaN(num)) {
        throw new Error(`invalid float "${raw}" for "${field.name}"`);
      }
      return num;
    }
    default:
      throw new Error(`unexpected scalar type ${field.T} for "${field.name}"`);
  }
}

function parseEnum(info: EnumInfo, raw: string): number {
  const [, enumObj, prefix] = info;
  if (/^[+-]?\d+$/.test(raw)) {
    return Number(raw);
  }
  const direct = enumObj[raw];
  if (typeof direct === "number") {
    return direct;
  }
  if (prefix !== undefined && raw.startsWith(prefix)) {
    const stripped = enumObj[raw.slice(prefix.length)];
    if (typeof stripped === "number") {
      return stripped;
    }
  }
  throw new Error(`unknown enum value "${raw}" for ${info[0]}`);
}

function unescapeString(text: string): string {
  let out = "";
  let i = 0;
  while (i < text.length) {
    const ch = text[i]!;
    if (ch !== "\\") {
      out += ch;
      i += 1;
      continue;
    }
    if (i + 1 >= text.length) {
      throw new Error("unterminated escape sequence in string literal");
    }
    const next = text[i + 1]!;
    i += 2;
    switch (next) {
      case "n":
        out += "\n";
        break;
      case "t":
        out += "\t";
        break;
      case "r":
        out += "\r";
        break;
      case "\\":
        out += "\\";
        break;
      case '"':
        out += '"';
        break;
      case "'":
        out += "'";
        break;
      case "a":
        out += "\x07";
        break;
      case "b":
        out += "\b";
        break;
      case "f":
        out += "\f";
        break;
      case "v":
        out += "\v";
        break;
      case "x": {
        const hex = text.slice(i, i + 2);
        if (!/^[0-9a-fA-F]{2}$/.test(hex)) {
          throw new Error(`invalid hex escape \\x${hex}`);
        }
        out += String.fromCharCode(parseInt(hex, 16));
        i += 2;
        break;
      }
      default:
        if (next >= "0" && next <= "7") {
          let oct = next;
          for (let k = 0; k < 2 && i < text.length && text[i]! >= "0" && text[i]! <= "7"; k += 1) {
            oct += text[i]!;
            i += 1;
          }
          out += String.fromCharCode(parseInt(oct, 8));
        } else {
          out += next;
        }
        break;
    }
  }
  return out;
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
        if (text[end] === "\\") {
          end += 2;
        } else {
          end += 1;
        }
      }
      if (end >= text.length) {
        throw new Error("unterminated string literal in textproto");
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
    while (end < text.length && !/[\s{}<>:;,[\]"'#]/.test(text[end]!)) {
      end += 1;
    }
    tokens.push(text.slice(index, end));
    index = end;
  }
  return tokens;
}
