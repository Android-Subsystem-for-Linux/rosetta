// QuickJS 没有 TextEncoder/TextDecoder，protobuf-ts 运行时编码字符串时需要它们。
import utf8 from "@protobufjs/utf8";

class TextEncoderShim {
  encode(text: string): Uint8Array {
    const buffer = new Uint8Array(utf8.length(text));
    return buffer.subarray(0, utf8.write(text, buffer, 0));
  }
}

class TextDecoderShim {
  decode(bytes: Uint8Array): string {
    return utf8.read(bytes, 0, bytes.length);
  }
}

const globals = globalThis as unknown as Record<string, unknown>;
if (globals["TextEncoder"] === undefined) {
  globals["TextEncoder"] = TextEncoderShim;
}
if (globals["TextDecoder"] === undefined) {
  globals["TextDecoder"] = TextDecoderShim;
}
