import {
	ClientStreamingCall,
	Deferred,
	DeferredState,
	DuplexStreamingCall,
	RpcError,
	RpcOutputStreamController,
	ServerStreamingCall,
	UnaryCall,
	mergeRpcOptions,
} from "@protobuf-ts/runtime-rpc";
import type {
	MethodInfo,
	RpcInputStream,
	RpcMetadata,
	RpcOptions,
	RpcStatus,
	RpcTransport,
} from "@protobuf-ts/runtime-rpc";
import type { ServerFrame } from "../gen/grpcjsb/frame.js";
import { decodeMetadata, encodeMetadata, statusCodeToName } from "./codec.js";
import { getGlobalGrpcJsbHub } from "./hub.js";
import type { GrpcJsbHub } from "./hub.js";

function fullMethodName<I extends object, O extends object>(method: MethodInfo<I, O>): string {
	return `${method.service.typeName}/${method.name}`;
}

function resolveTimeoutMs(timeout: RpcOptions["timeout"]): number | null {
	if (timeout === undefined) return null;
	if (typeof timeout === "number") return timeout > 0 ? timeout : 0;
	return Math.max(0, timeout.getTime() - Date.now());
}

interface StreamControl {
	readonly streamId: number;
	readonly headers: Deferred<RpcMetadata>;
	readonly status: Deferred<RpcStatus>;
	readonly trailers: Deferred<RpcMetadata>;
	cancel(code: string, message: string): void;
	finish(): void;
}

export class GrpcJsbTransport implements RpcTransport {
	private readonly hubProvider: () => GrpcJsbHub;
	private readonly defaultOptions: RpcOptions;

	constructor(hub?: GrpcJsbHub, defaultOptions?: Partial<RpcOptions>) {
		this.hubProvider = hub
			? () => hub
			: () => {
					const globalHub = getGlobalGrpcJsbHub();
					if (!globalHub) {
						throw new RpcError("gRPC JSB bridge is not available", "UNAVAILABLE");
					}
					return globalHub;
				};
		this.defaultOptions = defaultOptions ? mergeRpcOptions({}, defaultOptions) : {};
	}

	mergeOptions(options?: Partial<RpcOptions>): RpcOptions {
		return mergeRpcOptions(this.defaultOptions, options);
	}

	unary<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		input: I,
		options: RpcOptions,
	): UnaryCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const response = new Deferred<O>();
		const { hub, control } = this.startStream(method, requestHeaders, options, {
			onMessage: (bytes) => {
				if (response.state === DeferredState.PENDING) {
					response.resolve(method.O.fromBinary(bytes, options.binaryOptions));
				}
			},
			onOkClose: () => {
				if (response.state === DeferredState.PENDING) {
					response.rejectPending(new RpcError("Unary RPC completed without response message", "INTERNAL"));
				}
			},
			onError: (err) => {
				response.rejectPending(err);
			},
		});

		if (control.status.state === DeferredState.PENDING) {
			hub.send({
				streamId: control.streamId,
				kind: { oneofKind: "message", message: method.I.toBinary(input, options.binaryOptions) },
			});
			hub.send({
				streamId: control.streamId,
				kind: { oneofKind: "halfClose", halfClose: true },
			});
		}

		return new UnaryCall<I, O>(
			method,
			requestHeaders,
			input,
			control.headers.promise,
			response.promise,
			control.status.promise,
			control.trailers.promise,
		);
	}

	serverStreaming<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		input: I,
		options: RpcOptions,
	): ServerStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const outStream = new RpcOutputStreamController<O>();
		const { hub, control } = this.startStream(method, requestHeaders, options, {
			onMessage: (bytes) => {
				if (!outStream.closed) {
					outStream.notifyMessage(method.O.fromBinary(bytes, options.binaryOptions));
				}
			},
			onOkClose: () => {
				if (!outStream.closed) outStream.notifyComplete();
			},
			onError: (err) => {
				if (!outStream.closed) outStream.notifyError(err);
			},
		});

		if (control.status.state === DeferredState.PENDING) {
			hub.send({
				streamId: control.streamId,
				kind: { oneofKind: "message", message: method.I.toBinary(input, options.binaryOptions) },
			});
			hub.send({
				streamId: control.streamId,
				kind: { oneofKind: "halfClose", halfClose: true },
			});
		}

		return new ServerStreamingCall<I, O>(
			method,
			requestHeaders,
			input,
			control.headers.promise,
			outStream,
			control.status.promise,
			control.trailers.promise,
		);
	}

	clientStreaming<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): ClientStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const response = new Deferred<O>();
		const { hub, control } = this.startStream(method, requestHeaders, options, {
			onMessage: (bytes) => {
				if (response.state === DeferredState.PENDING) {
					response.resolve(method.O.fromBinary(bytes, options.binaryOptions));
				}
			},
			onOkClose: () => {
				if (response.state === DeferredState.PENDING) {
					response.rejectPending(new RpcError("Client-streaming RPC completed without response", "INTERNAL"));
				}
			},
			onError: (err) => {
				response.rejectPending(err);
			},
		});

		const requests = this.createInputStream(hub, control, method, options);
		return new ClientStreamingCall<I, O>(
			method,
			requestHeaders,
			requests,
			control.headers.promise,
			response.promise,
			control.status.promise,
			control.trailers.promise,
		);
	}

	duplex<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): DuplexStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const outStream = new RpcOutputStreamController<O>();
		const { hub, control } = this.startStream(method, requestHeaders, options, {
			onMessage: (bytes) => {
				if (!outStream.closed) {
					outStream.notifyMessage(method.O.fromBinary(bytes, options.binaryOptions));
				}
			},
			onOkClose: () => {
				if (!outStream.closed) outStream.notifyComplete();
			},
			onError: (err) => {
				if (!outStream.closed) outStream.notifyError(err);
			},
		});

		const requests = this.createInputStream(hub, control, method, options);
		return new DuplexStreamingCall<I, O>(
			method,
			requestHeaders,
			requests,
			control.headers.promise,
			outStream,
			control.status.promise,
			control.trailers.promise,
		);
	}

	private createInputStream<I extends object, O extends object>(
		hub: GrpcJsbHub,
		control: StreamControl,
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): RpcInputStream<I> {
		let completed = false;
		return {
			send(message: I): Promise<void> {
				if (completed || control.status.state !== DeferredState.PENDING) {
					return Promise.reject(new RpcError("Cannot send on closed stream", "FAILED_PRECONDITION"));
				}
				hub.send({
					streamId: control.streamId,
					kind: { oneofKind: "message", message: method.I.toBinary(message, options.binaryOptions) },
				});
				return Promise.resolve();
			},
			complete(): Promise<void> {
				if (completed) return Promise.resolve();
				completed = true;
				if (control.status.state === DeferredState.PENDING) {
					hub.send({
						streamId: control.streamId,
						kind: { oneofKind: "halfClose", halfClose: true },
					});
				}
				return Promise.resolve();
			},
		};
	}

	private startStream<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		requestHeaders: RpcMetadata,
		options: RpcOptions,
		callbacks: {
			onMessage: (bytes: Uint8Array) => void;
			onOkClose: () => void;
			onError: (err: RpcError) => void;
		},
	): { hub: GrpcJsbHub; control: StreamControl } {
		const hub = this.hubProvider();
		const streamId = hub.nextStreamId();
		const headers = new Deferred<RpcMetadata>();
		const status = new Deferred<RpcStatus>();
		const trailers = new Deferred<RpcMetadata>();
		let finished = false;
		let timer: ReturnType<typeof setTimeout> | null = null;
		let unsubscribe: () => void = () => {};

		const cleanup = (): void => {
			if (finished) return;
			finished = true;
			unsubscribe();
			if (timer !== null) {
				clearTimeout(timer);
				timer = null;
			}
			if (options.abort) {
				options.abort.removeEventListener("abort", onAbort);
			}
		};

		const failLocally = (code: string, message: string, sendCancel: boolean): void => {
			if (finished) return;
			cleanup();
			if (sendCancel) {
				hub.send({ streamId, kind: { oneofKind: "cancel", cancel: true } });
			}
			const err = new RpcError(message, code);
			err.methodName = method.name;
			err.serviceName = method.service.typeName;
			headers.rejectPending(err);
			status.rejectPending(err);
			trailers.rejectPending(err);
			callbacks.onError(err);
		};

		const onAbort = (): void => {
			failLocally("CANCELLED", "RPC aborted by caller", true);
		};

		const control: StreamControl = {
			streamId,
			headers,
			status,
			trailers,
			cancel: (code, message) => failLocally(code, message, true),
			finish: cleanup,
		};

		if (options.abort?.aborted) {
			failLocally("CANCELLED", "RPC aborted before start", false);
			return { hub, control };
		}

		unsubscribe = hub.subscribe(streamId, (frame: ServerFrame) => {
			if (finished) return;
			switch (frame.kind.oneofKind) {
				case "headers":
					headers.resolvePending(decodeMetadata(frame.kind.headers.headers));
					break;
				case "message":
					headers.resolvePending({});
					try {
						callbacks.onMessage(frame.kind.message);
					} catch (e) {
						failLocally("INTERNAL", e instanceof Error ? e.message : String(e), true);
					}
					break;
				case "close": {
					cleanup();
					const close = frame.kind.close;
					const meta = decodeMetadata(close.trailers);
					const codeName = statusCodeToName(close.statusCode);
					if (close.statusCode === 0) {
						headers.resolvePending({});
						callbacks.onOkClose();
						trailers.resolvePending(meta);
						status.resolvePending({ code: codeName, detail: close.statusMessage });
					} else {
						const err = new RpcError(close.statusMessage || codeName, codeName, meta);
						err.methodName = method.name;
						err.serviceName = method.service.typeName;
						headers.rejectPending(err);
						trailers.rejectPending(err);
						status.rejectPending(err);
						callbacks.onError(err);
					}
					break;
				}
				default:
					break;
			}
		});

		if (options.abort) {
			options.abort.addEventListener("abort", onAbort, { once: true });
		}
		const timeoutMs = resolveTimeoutMs(options.timeout);
		if (timeoutMs !== null) {
			timer = setTimeout(() => {
				failLocally("DEADLINE_EXCEEDED", `RPC deadline exceeded (${timeoutMs}ms)`, true);
			}, timeoutMs);
		}

		hub.send({
			streamId,
			kind: {
				oneofKind: "start",
				start: {
					method: fullMethodName(method),
					headers: encodeMetadata(requestHeaders),
				},
			},
		});

		return { hub, control };
	}
}
