// 注册 QuickJS 缺失的标准 Web / Node 全局：TextEncoder、TextDecoder、AbortController、AbortSignal、定时器。
import * as os from "os";
import utf8Codec from "@protobufjs/utf8";

class DevToolsTextEncoder {
  encode(input = ""): Uint8Array {
    const buffer = new Uint8Array(utf8Codec.length(input));
    const written = utf8Codec.write(input, buffer, 0);
    return buffer.subarray(0, written);
  }
}

class DevToolsTextDecoder {
  decode(input?: ArrayBufferView | ArrayBuffer): string {
    if (input === undefined) {
      return "";
    }
    const bytes =
      input instanceof ArrayBuffer
        ? new Uint8Array(input)
        : new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    return utf8Codec.read(bytes, 0, bytes.length);
  }
}

class DevToolsAbortSignal implements AbortSignal {
  private _aborted = false;
  private _reason: unknown = undefined;
  private readonly listeners = new Set<() => void>();

  get aborted(): boolean {
    return this._aborted;
  }

  get reason(): unknown {
    return this._reason;
  }

  addEventListener(
    type: "abort",
    listener: () => void,
    options?: { once?: boolean },
  ): void {
    if (type !== "abort" || this._aborted) {
      return;
    }
    if (options?.once === true) {
      const wrapped = (): void => {
        this.listeners.delete(wrapped);
        listener();
      };
      this.listeners.add(wrapped);
      return;
    }
    this.listeners.add(listener);
  }

  removeEventListener(type: "abort", listener: () => void): void {
    if (type !== "abort") {
      return;
    }
    this.listeners.delete(listener);
  }

  throwIfAborted(): void {
    if (this._aborted) {
      throw this._reason;
    }
  }

  /** @internal */
  _fire(reason?: unknown): void {
    if (this._aborted) {
      return;
    }
    this._aborted = true;
    this._reason = reason !== undefined ? reason : new Error("This operation was aborted");
    const callbacks = [...this.listeners];
    this.listeners.clear();
    for (const callback of callbacks) {
      callback();
    }
  }

  static abort(reason?: unknown): AbortSignal {
    const signal = new DevToolsAbortSignal();
    signal._fire(reason);
    return signal;
  }

  static timeout(ms: number): AbortSignal {
    const signal = new DevToolsAbortSignal();
    os.setTimeout(() => {
      signal._fire(new Error("The operation timed out"));
    }, Math.max(0, ms));
    return signal;
  }

  static any(signals: readonly AbortSignal[]): AbortSignal {
    const combined = new DevToolsAbortSignal();
    for (const source of signals) {
      if (source.aborted) {
        combined._fire(source.reason);
        return combined;
      }
    }
    const cleanups: (() => void)[] = [];
    const onAbort = (source: AbortSignal): void => {
      for (const cleanup of cleanups.splice(0)) {
        cleanup();
      }
      combined._fire(source.reason);
    };
    for (const source of signals) {
      const listener = (): void => onAbort(source);
      source.addEventListener("abort", listener);
      cleanups.push(() => source.removeEventListener("abort", listener));
    }
    return combined;
  }
}

class DevToolsAbortController implements AbortController {
  readonly signal = new DevToolsAbortSignal();

  abort(reason?: unknown): void {
    this.signal._fire(reason);
  }
}

const g = globalThis as unknown as Record<string, unknown>;
if (g["TextEncoder"] === undefined) {
  g["TextEncoder"] = DevToolsTextEncoder;
}
if (g["TextDecoder"] === undefined) {
  g["TextDecoder"] = DevToolsTextDecoder;
}
if (g["AbortSignal"] === undefined) {
  g["AbortSignal"] = DevToolsAbortSignal;
}
if (g["AbortController"] === undefined) {
  g["AbortController"] = DevToolsAbortController;
}
if (g["setTimeout"] === undefined) {
  g["setTimeout"] = (cb: () => void, ms = 0): number => os.setTimeout(cb, ms);
}
if (g["clearTimeout"] === undefined) {
  g["clearTimeout"] = (id: number): void => os.clearTimeout(id);
}
if (g["setInterval"] === undefined) {
  g["setInterval"] = (cb: () => void, ms = 0): number => os.setInterval(cb, ms);
}
if (g["clearInterval"] === undefined) {
  g["clearInterval"] = (id: number): void => os.clearInterval(id);
}
