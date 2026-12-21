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
import { getGlobalGrpcJsbChannel } from "./channel.js";
import type { GrpcJsbChannel, GrpcJsbClientStream } from "./channel.js";

function fullMethodName<I extends object, O extends object>(method: MethodInfo<I, O>): string {
	return `${method.service.typeName}/${method.name}`;
}

function resolveTimeoutMs(timeout: RpcOptions["timeout"]): number | null {
	if (timeout === undefined) return null;
	if (typeof timeout === "number") return timeout > 0 ? timeout : 0;
	return Math.max(0, timeout.getTime() - Date.now());
}

interface ResponseSink {
	onMessage(payload: Uint8Array): void;
	onOkClose(): void;
	onError(err: RpcError): void;
}

interface ActiveCall {
	readonly stream: GrpcJsbClientStream | null;
	readonly headers: Deferred<RpcMetadata>;
	readonly status: Deferred<RpcStatus>;
	readonly trailers: Deferred<RpcMetadata>;
	isPending(): boolean;
}

export class GrpcJsbTransport implements RpcTransport {
	private readonly channelProvider: () => GrpcJsbChannel;
	private readonly defaultOptions: RpcOptions;

	constructor(channel?: GrpcJsbChannel, defaultOptions?: Partial<RpcOptions>) {
		this.channelProvider = channel
			? () => channel
			: () => {
					const globalChannel = getGlobalGrpcJsbChannel();
					if (!globalChannel) {
						throw new RpcError("gRPC JSB bridge is not available", "UNAVAILABLE");
					}
					return globalChannel;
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
		const payload = method.I.toBinary(input, options.binaryOptions);
		const { response, sink } = this.createSingleResponseSink(
			method,
			options,
			"Unary RPC completed without response message",
		);
		const call = this.openCall(method, requestHeaders, options, sink);
		this.sendSinglePayload(call, payload);

		return new UnaryCall<I, O>(
			method,
			requestHeaders,
			input,
			call.headers.promise,
			response.promise,
			call.status.promise,
			call.trailers.promise,
		);
	}

	serverStreaming<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		input: I,
		options: RpcOptions,
	): ServerStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const payload = method.I.toBinary(input, options.binaryOptions);
		const { outStream, sink } = this.createStreamResponseSink(method, options);
		const call = this.openCall(method, requestHeaders, options, sink);
		this.sendSinglePayload(call, payload);

		return new ServerStreamingCall<I, O>(
			method,
			requestHeaders,
			input,
			call.headers.promise,
			outStream,
			call.status.promise,
			call.trailers.promise,
		);
	}

	clientStreaming<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): ClientStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const { response, sink } = this.createSingleResponseSink(
			method,
			options,
			"Client-streaming RPC completed without response",
		);
		const call = this.openCall(method, requestHeaders, options, sink);
		const requests = this.createInputStream(call, method, options);

		return new ClientStreamingCall<I, O>(
			method,
			requestHeaders,
			requests,
			call.headers.promise,
			response.promise,
			call.status.promise,
			call.trailers.promise,
		);
	}

	duplex<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): DuplexStreamingCall<I, O> {
		const requestHeaders: RpcMetadata = options.meta ? { ...options.meta } : {};
		const { outStream, sink } = this.createStreamResponseSink(method, options);
		const call = this.openCall(method, requestHeaders, options, sink);
		const requests = this.createInputStream(call, method, options);

		return new DuplexStreamingCall<I, O>(
			method,
			requestHeaders,
			requests,
			call.headers.promise,
			outStream,
			call.status.promise,
			call.trailers.promise,
		);
	}

	private createSingleResponseSink<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
		missingMessageDetail: string,
	): { response: Deferred<O>; sink: ResponseSink } {
		const response = new Deferred<O>();
		const sink: ResponseSink = {
			onMessage: (bytes) => {
				if (response.state === DeferredState.PENDING) {
					response.resolve(method.O.fromBinary(bytes, options.binaryOptions));
				}
			},
			onOkClose: () => {
				if (response.state === DeferredState.PENDING) {
					response.rejectPending(new RpcError(missingMessageDetail, "INTERNAL"));
				}
			},
			onError: (err) => {
				response.rejectPending(err);
			},
		};
		return { response, sink };
	}

	private createStreamResponseSink<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): { outStream: RpcOutputStreamController<O>; sink: ResponseSink } {
		const outStream = new RpcOutputStreamController<O>();
		const sink: ResponseSink = {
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
		};
		return { outStream, sink };
	}

	private sendSinglePayload(call: ActiveCall, payload: Uint8Array): void {
		if (call.stream && call.isPending()) {
			call.stream.send(payload);
			call.stream.halfClose();
		}
	}

	private createInputStream<I extends object, O extends object>(
		call: ActiveCall,
		method: MethodInfo<I, O>,
		options: RpcOptions,
	): RpcInputStream<I> {
		let completed = false;
		return {
			send(message: I): Promise<void> {
				if (completed || !call.stream || !call.isPending()) {
					return Promise.reject(new RpcError("Cannot send on closed stream", "FAILED_PRECONDITION"));
				}
				call.stream.send(method.I.toBinary(message, options.binaryOptions));
				return Promise.resolve();
			},
			complete(): Promise<void> {
				if (completed) return Promise.resolve();
				completed = true;
				if (call.stream && call.isPending()) {
					call.stream.halfClose();
				}
				return Promise.resolve();
			},
		};
	}

	private openCall<I extends object, O extends object>(
		method: MethodInfo<I, O>,
		requestHeaders: RpcMetadata,
		options: RpcOptions,
		sink: ResponseSink,
	): ActiveCall {
		const channel = this.channelProvider();
		const headers = new Deferred<RpcMetadata>();
		const status = new Deferred<RpcStatus>();
		const trailers = new Deferred<RpcMetadata>();
		let finished = false;
		let timer: ReturnType<typeof setTimeout> | null = null;
		let stream: GrpcJsbClientStream | null = null;

		const cleanup = (): void => {
			if (finished) return;
			finished = true;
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
			if (sendCancel && stream) {
				stream.cancel();
			}
			const err = new RpcError(message, code);
			err.methodName = method.name;
			err.serviceName = method.service.typeName;
			headers.rejectPending(err);
			status.rejectPending(err);
			trailers.rejectPending(err);
			sink.onError(err);
		};

		const onAbort = (): void => {
			failLocally("CANCELLED", "RPC aborted by caller", true);
		};

		if (options.abort?.aborted) {
			failLocally("CANCELLED", "RPC aborted before start", false);
			return { stream: null, headers, status, trailers, isPending: () => false };
		}

		const timeoutMs = resolveTimeoutMs(options.timeout);
		if (options.abort) {
			options.abort.addEventListener("abort", onAbort, { once: true });
		}
		if (timeoutMs !== null) {
			timer = setTimeout(() => {
				failLocally("DEADLINE_EXCEEDED", `RPC deadline exceeded (${timeoutMs}ms)`, true);
			}, timeoutMs);
		}

		stream = channel.openStream(fullMethodName(method), requestHeaders, timeoutMs, {
			onHeaders: (responseHeaders) => {
				if (!finished) {
					headers.resolvePending(responseHeaders);
				}
			},
			onMessage: (payload) => {
				if (finished) return;
				headers.resolvePending({});
				try {
					sink.onMessage(payload);
				} catch (e) {
					failLocally("INTERNAL", e instanceof Error ? e.message : String(e), true);
				}
			},
			onClose: (closeStatus, responseTrailers) => {
				if (finished) return;
				cleanup();
				if (closeStatus.code === "OK") {
					headers.resolvePending({});
					sink.onOkClose();
					trailers.resolvePending(responseTrailers);
					status.resolvePending(closeStatus);
				} else {
					const err = new RpcError(
						closeStatus.detail || closeStatus.code,
						closeStatus.code,
						responseTrailers,
					);
					err.methodName = method.name;
					err.serviceName = method.service.typeName;
					headers.rejectPending(err);
					trailers.rejectPending(err);
					status.rejectPending(err);
					sink.onError(err);
				}
			},
		});

		return {
			stream,
			headers,
			status,
			trailers,
			isPending: () => !finished && status.state === DeferredState.PENDING,
		};
	}
}
