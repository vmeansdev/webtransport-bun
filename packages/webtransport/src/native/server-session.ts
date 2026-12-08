import type { Duplex, Writable } from "node:stream";
import { normalizeCloseInfo, validateCloseInfo } from "../close-info.js";
import {
	E_SESSION_CLOSED,
	unwrapNativeValue,
	WebTransportError,
} from "../errors.js";
import { registerSessionWebStreams } from "../server-internals.js";
import { BidiStream, SendStream, SessionStreams } from "../streams.js";
import type { CloseInfo, ErrorCode } from "../types.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
	NativeSessionHandle,
} from "./addon-types.js";
import {
	createIncomingDatagramIterator,
	datagramBatchSize,
} from "./datagrams.js";
import { toWebTransportError } from "./error-helpers.js";
import {
	raceDrainingWithClosed,
	runDiscardOp,
	runProbeOp,
	sendNativeDatagram,
	sendNativeDatagramBatch,
} from "./session-common.js";
import { boundNativeCapacityWait, openStreamWithWait } from "./stream-open.js";
import type {
	QuicConnectionStats,
	SessionMetricsSnapshot,
} from "./types-metrics.js";
import type {
	BufferSource,
	ServerSession,
	StreamOpenOptions,
	WebTransportBidirectionalStream,
	WebTransportReceiveStream,
} from "./types-session.js";
import {
	createServerBidiWebStreams,
	createServerIncomingBidiStreams,
	createServerSendWebStream,
	type ServerStreamResource,
} from "./web-streams-server-bidi.js";
import { createServerIncomingUniStreams } from "./web-streams-server-uni.js";

/** @internal */
export class NativeServerSession implements ServerSession {
	#nativeHandle: NativeSessionHandle;
	#closedPromise: Promise<CloseInfo>;
	#closed = false;
	#requestedCloseInfo: CloseInfo | null = null;
	#streamOpenWaitTimeoutMs: number;
	#incomingDatagramsCache: AsyncIterable<Uint8Array> | null = null;
	#drainingPromise: Promise<void> | null = null;
	#incomingBidiCache: ReadableStream<WebTransportBidirectionalStream> | null =
		null;
	#incomingUniCache: ReadableStream<WebTransportReceiveStream> | null = null;
	/**
	 * Streams opened as W3C pairs (`/portable`), held until they finish or the
	 * session ends, like the accepted ones.
	 */
	#webStreams = new Set<ServerStreamResource>();
	/** Streams opened as Node streams (the root `ServerSession` surface). */
	#nodeStreams = new SessionStreams();
	#has0Rtt: boolean;
	#handshakeConfirmedLatch = false;

	constructor(
		nativeHandle: NativeSessionHandle,
		closedPromise: Promise<CloseInfo>,
		streamOpenWaitTimeoutMs: number,
	) {
		this.#nativeHandle = nativeHandle;
		this.#streamOpenWaitTimeoutMs = streamOpenWaitTimeoutMs;
		this.#has0Rtt = nativeHandle.has0Rtt ?? false;
		this.#closedPromise = closedPromise.then(
			(info) => this.#requestedCloseInfo ?? normalizeCloseInfo(info, undefined),
		);
		this.#closedPromise.then(() => {
			this.#closed = true;
			for (const stream of this.#webStreams) stream.endWithSession();
			this.#webStreams.clear();
			this.#nodeStreams.end();
		});
		registerSessionWebStreams(this, {
			createBidirectionalStream: async (options) => {
				const handle = await this.#openNativeStream("bidi", options);
				return this.#trackWebStream((onDisposed) => {
					const { resource, stream } = createServerBidiWebStreams(
						handle as NativeBidiStreamHandle,
						onDisposed,
					);
					return { resource, value: stream };
				});
			},
			createUnidirectionalStream: async (options) => {
				const handle = await this.#openNativeStream("uni", options);
				return this.#trackWebStream((onDisposed) => {
					const { resource, writable } = createServerSendWebStream(
						handle as NativeSendStreamHandle,
						onDisposed,
					);
					return { resource, value: writable };
				});
			},
		});
	}

	/** Open a native stream, waiting for a slot under `waitUntilAvailable`. */
	async #openNativeStream(
		kind: "bidi" | "uni",
		options?: StreamOpenOptions,
	): Promise<unknown> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const open =
			kind === "bidi"
				? () => this.#nativeHandle.createBidiStream()
				: () => this.#nativeHandle.createUniStream();
		try {
			return await openStreamWithWait(
				() => open().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, kind),
			);
		} catch (err) {
			throw toWebTransportError(err);
		}
	}

	#trackWebStream<T>(
		wrap: (onDisposed: (resource: ServerStreamResource) => void) => {
			resource: ServerStreamResource;
			value: T;
		},
	): T {
		const { resource, value } = wrap((r) => this.#webStreams.delete(r));
		if (this.#closed) resource.endWithSession();
		else this.#webStreams.add(resource);
		return value;
	}

	get id(): string {
		return this.#nativeHandle.id;
	}

	get peer(): { ip: string; port: number } {
		return {
			ip: this.#nativeHandle.peerIp,
			port: this.#nativeHandle.peerPort,
		};
	}

	get has0Rtt(): boolean {
		return this.#has0Rtt;
	}

	get accepted0Rtt(): boolean {
		return this.#has0Rtt;
	}

	get handshakeConfirmed(): boolean {
		if (!this.#handshakeConfirmedLatch) {
			this.#handshakeConfirmedLatch =
				this.#nativeHandle.handshakeConfirmed ?? true;
		}
		return this.#handshakeConfirmedLatch;
	}

	get ready(): Promise<void> {
		return Promise.resolve();
	}

	get closed(): Promise<CloseInfo> {
		return this.#closedPromise;
	}

	get draining(): Promise<void> {
		this.#drainingPromise ??= raceDrainingWithClosed(
			this.#nativeHandle,
			this.#closedPromise,
		);
		return this.#drainingPromise;
	}

	close(info?: CloseInfo): void {
		validateCloseInfo(info);
		if (!this.#closed) {
			this.#requestedCloseInfo = normalizeCloseInfo(info);
			try {
				this.#nativeHandle.close(info?.code ?? null, info?.reason ?? null);
			} catch (err) {
				this.#requestedCloseInfo = null;
				throw err;
			}
			this.#closed = true;
		}
	}

	drain(): void {
		if (!this.#closed) this.#nativeHandle.drain?.();
	}

	goAway(): void {
		if (!this.#closed) this.#nativeHandle.goAway?.();
	}

	sendDatagram(data: BufferSource): Promise<void> {
		return sendNativeDatagram(this.#nativeHandle, this.#closed, data);
	}

	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }> {
		return sendNativeDatagramBatch(this.#nativeHandle, this.#closed, datagrams);
	}

	incomingDatagrams(): AsyncIterable<Uint8Array> {
		if (!this.#incomingDatagramsCache) {
			this.#incomingDatagramsCache = createIncomingDatagramIterator(
				this.#nativeHandle,
				() => this.#closed,
				datagramBatchSize,
				(err) => toWebTransportError(err),
			);
		}
		return this.#incomingDatagramsCache;
	}

	/** @internal */
	discardIncomingDatagram(timeoutMs?: number) {
		const h = this.#nativeHandle;
		return runDiscardOp(this.#closed, h.discardDatagram?.bind(h), timeoutMs);
	}

	/** @internal */
	discardIncomingDatagrams(timeoutMs?: number) {
		const h = this.#nativeHandle;
		return runDiscardOp(this.#closed, h.discardDatagrams?.bind(h), timeoutMs);
	}

	/** @internal */
	discardIncomingBidiStreams(timeoutMs?: number) {
		const h = this.#nativeHandle;
		return runDiscardOp(this.#closed, h.discardBidiStreams?.bind(h), timeoutMs);
	}

	/** @internal */
	discardIncomingUniStreams(timeoutMs?: number) {
		const h = this.#nativeHandle;
		return runDiscardOp(this.#closed, h.discardUniStreams?.bind(h), timeoutMs);
	}

	/** @internal */
	__handleIncomingBidiProbe(): Promise<boolean> {
		const h = this.#nativeHandle;
		return runProbeOp(this.#closed, h.handleBidiProbe?.bind(h), false);
	}

	/** @internal */
	__handleIncomingUniProbe(): Promise<number> {
		const h = this.#nativeHandle;
		return runProbeOp(this.#closed, h.handleUniProbe?.bind(h), 0);
	}

	/** @internal */
	__enableIncomingBidiDiscard(): void {
		this.#nativeHandle.enableBidiDiscard?.();
	}

	/** @internal */
	__enableIncomingUniDiscard(): void {
		this.#nativeHandle.enableUniDiscard?.();
	}

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Duplex> {
		const nativeStream = (await this.#openNativeStream("bidi", options)) as any;
		return this.#nodeStreams.track(
			new BidiStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			}),
		);
	}

	get incomingBidirectionalStreams(): ReadableStream<WebTransportBidirectionalStream> {
		if (!this.#incomingBidiCache) {
			this.#incomingBidiCache = createServerIncomingBidiStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#closedPromise,
			);
		}
		return this.#incomingBidiCache;
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Writable> {
		const nativeStream = (await this.#openNativeStream("uni", options)) as any;
		return this.#nodeStreams.track(
			new SendStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			}),
		);
	}

	get incomingUnidirectionalStreams(): ReadableStream<WebTransportReceiveStream> {
		if (!this.#incomingUniCache) {
			this.#incomingUniCache = createServerIncomingUniStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#closedPromise,
			);
		}
		return this.#incomingUniCache;
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return this.#nativeHandle.metricsSnapshot();
	}

	/** @internal */
	_connectionStats(): QuicConnectionStats | null {
		return typeof this.#nativeHandle.connectionStats === "function"
			? (this.#nativeHandle.connectionStats() ?? null)
			: null;
	}
}
