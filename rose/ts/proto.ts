import protobuf from "protobufjs";
import descriptor from "rose:proto-descriptor";

// .proto 只在构建期解析一次，产物是描述符 JSON；运行期不再碰文本 schema。
const root = protobuf.Root.fromJSON(descriptor as protobuf.INamespace);

export type Message = Record<string, unknown>;

export function lookup(name: string): protobuf.Type {
  return root.lookupType(name);
}

export function encode(name: string, value: Message): Uint8Array {
  const type = lookup(name);
  const error = type.verify(value);
  if (error !== null) {
    throw new Error(`${name}: ${error}`);
  }
  return type.encode(type.create(value)).finish();
}

export function decode(name: string, bytes: Uint8Array): Message {
  const type = lookup(name);
  const object = type.toObject(type.decode(bytes), { defaults: false }) as Message;
  // protobufjs 的 oneofs 选项不稳定，判别字段自己补：会话状态机靠它分派。
  if (type.oneofs !== undefined) {
    for (const [oneofName, oneof] of Object.entries(type.oneofs)) {
      if (object[oneofName] !== undefined) {
        continue;
      }
      const set = oneof.oneof.find((field) => object[field] !== undefined);
      if (set !== undefined) {
        object[oneofName] = set;
      }
    }
  }
  return object;
}

/** 解析二进制 proto；字段不合法时返回 null，由调用方决定回退策略。 */
export function tryDecode(name: string, bytes: Uint8Array): Message | null {
  try {
    return decode(name, bytes);
  } catch {
    return null;
  }
}

export function enumValue(name: string, value: string): number {
  const found = root.lookupEnum(name);
  const index = found.values[value];
  if (index === undefined) {
    throw new Error(`unknown enum value ${name}.${value}`);
  }
  return index;
}
