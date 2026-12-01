// QuickJS 没有 TextEncoder/TextDecoder，protobuf-ts 运行时编码字符串时需要它们。
import { utf8Decode, utf8Encode } from "./io";

class TextEncoderShim {
  encode(text: string): Uint8Array {
    return utf8Encode(text);
  }
}

class TextDecoderShim {
  decode(bytes: Uint8Array): string {
    return utf8Decode(bytes);
  }
}

const globals = globalThis as unknown as Record<string, unknown>;
if (globals["TextEncoder"] === undefined) {
  globals["TextEncoder"] = TextEncoderShim;
}
if (globals["TextDecoder"] === undefined) {
  globals["TextDecoder"] = TextDecoderShim;
}
