import type { Duplex, Writable } from "node:stream";
import {
	normalizeCloseInfo,
	validateCloseInfo,
} from "../../shared/options/close-info.js";
import type { WebTransportError } from "../../shared/errors.js";
import { BidiStream, SendStream } from "../streams/streams.js";
import type { CloseInfo } from "../../shared/types.js";
import type { NativeSessionHandle } from "../addon-types.js";
import {
	createIncomingDatagramIterator,
	datagramBatchSize,
} from "../datagrams/datagrams.js";
import { toWebTransportError } from "../error-helpers.js";
import { ServerSessionStreams } from "./server-session-streams.js";
import {
	raceDrainingWithClosed,
	runDiscardOp,
	runProbeOp,
	sendNativeDatagram,
	sendNativeDatagramBatch,
} from "./session-common.js";
import { type SessionIdleOptions, SessionIdleStreams } from "./session-idle.js";
import type {
	QuicConnectionStats,
	SessionMetricsSnapshot,
} from "../types/types-metrics.js";
import type {
	BufferSource,
	ServerSession,
	StreamOpenOptions,
	WebTransportBidirectionalStream,
	WebTransportReceiveStream,
} from "../types/types-session.js";
import type { SessionEndSignal } from "../streams/web-streams-server-accept.js";
import { createServerIncomingBidiStreams } from "../streams/web-streams-server-bidi.js";
import { createServerIncomingUniStreams } from "../streams/web-streams-server-uni.js";

/** @internal */
export class NativeServerSession implements ServerSession {
	#nativeHandle: NativeSessionHandle;
	#closedPromise: Promise<CloseInfo>;
	#closed = false;
	#requestedCloseInfo: CloseInfo | null = null;
	#incomingDatagramsCache: AsyncIterable<Uint8Array> | null = null;
	#drainingPromise: Promise<void> | null = null;
	#incomingBidiCache: ReadableStream<WebTransportBidirectionalStream> | null =
		null;
	#incomingUniCache: ReadableStream<WebTransportReceiveStream> | null = null;
	#streams: ServerSessionStreams;
	#idle: SessionIdleStreams;
	#has0Rtt: boolean;
	/** Run, synchronously, when the session ends for its streams: at
	 * `close()` or when `closed` settles, whichever is first. */
	#onEnd: (() => void)[] = [];
	readonly #ended: SessionEndSignal = {
		onEnd: (fn) => {
			if (this.#closed) fn();
			else this.#onEnd.push(fn);
		},
	};

	constructor(
		nativeHandle: NativeSessionHandle,
		closedPromise: Promise<CloseInfo>,
		streamOpenWaitTimeoutMs: number,
		/** Idle-stream metric and warning; off when omitted. */
		idle?: SessionIdleOptions,
	) {
		this.#nativeHandle = nativeHandle;
		this.#idle = new SessionIdleStreams(nativeHandle, idle);
		this.#has0Rtt = nativeHandle.has0Rtt ?? false;
		this.#closedPromise = closedPromise.then(
			(info) => this.#requestedCloseInfo ?? normalizeCloseInfo(info, undefined),
		);
		this.#streams = new ServerSessionStreams(
			nativeHandle,
			streamOpenWaitTimeoutMs,
			() => this.#closed,
			this.#idle,
			this.#closedPromise,
		);
		this.#closedPromise.then(() => this.#endStreams());
		this.#streams.registerWebOpens(this);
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
		return this.#nativeHandle.handshakeConfirmed ?? true;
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
			this.#endStreams();
		}
	}

	/** End every stream of the session, so no write resolves after close()
	 * returns (docs/SPEC.md, "Streams at session end"). */
	#endStreams(): void {
		this.#closed = true;
		this.#streams.end();
		this.#idle.end();
		for (const fn of this.#onEnd.splice(0)) fn();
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

	/** @internal Read the whole probe batch before switching to native discard. */
	async __readDatagramProbeBatch(): Promise<Uint8Array[] | null> {
		if (this.#closed) return null;
		if (datagramBatchSize > 0)
			return this.#nativeHandle.readDatagramBatch(datagramBatchSize);
		const item = await this.#nativeHandle.readDatagram();
		return item ? [item] : null;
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
		const nativeStream = (await this.#streams.open("bidi", options)) as any;
		return this.#streams.adoptNode(
			new BidiStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			}),
			nativeStream,
		);
	}

	get incomingBidirectionalStreams(): ReadableStream<WebTransportBidirectionalStream> {
		if (!this.#incomingBidiCache) {
			this.#incomingBidiCache = createServerIncomingBidiStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#ended,
				this.#closedPromise,
				this.#idle,
			);
		}
		return this.#incomingBidiCache;
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Writable> {
		const nativeStream = (await this.#streams.open("uni", options)) as any;
		return this.#streams.adoptNode(
			new SendStream({
				handleId: nativeStream?.id ?? 0,
				nativeHandle: nativeStream,
			}),
			nativeStream,
		);
	}

	get incomingUnidirectionalStreams(): ReadableStream<WebTransportReceiveStream> {
		if (!this.#incomingUniCache) {
			this.#incomingUniCache = createServerIncomingUniStreams(
				this.#nativeHandle,
				() => this.#closed,
				this.#ended,
				this.#closedPromise,
				this.#idle,
			);
		}
		return this.#incomingUniCache;
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return {
			...this.#nativeHandle.metricsSnapshot(),
			streamsIdle: this.#idle.count(),
		};
	}

	/** @internal */
	_connectionStats(): QuicConnectionStats | null {
		return typeof this.#nativeHandle.connectionStats === "function"
			? (this.#nativeHandle.connectionStats() ?? null)
			: null;
	}
}
