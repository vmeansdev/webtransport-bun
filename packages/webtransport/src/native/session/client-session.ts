import type { Duplex, Readable, Writable } from "node:stream";
import {
	normalizeCloseInfo,
	validateCloseInfo,
} from "../../shared/options/close-info.js";
import {
	E_SESSION_CLOSED,
	unwrapNativeValue,
	WebTransportError,
} from "../../shared/errors.js";
import {
	BidiStream,
	RecvStream,
	SendStream,
	type SessionEndable,
	SessionStreams,
} from "../streams/streams.js";
import type { CloseInfo, ErrorCode } from "../../shared/types.js";
import type {
	NativeBidiStreamHandle,
	NativeRecvStreamHandle,
	NativeSendStreamHandle,
} from "../addon-stream-types.js";
import type { NativeSessionHandle } from "../addon-types.js";
import {
	createIncomingDatagramIterator,
	datagramBatchSize,
} from "../datagrams/datagrams.js";
import { isSessionCloseError, toWebTransportError } from "../error-helpers.js";
import {
	flushClientClosesOnExit,
	raceDrainingWithClosed,
	sendNativeDatagram,
	sendNativeDatagramBatch,
} from "./session-common.js";
import { type SessionIdleOptions, SessionIdleStreams } from "./session-idle.js";
import {
	adoptOpenedStream,
	boundNativeCapacityWait,
	createPollingCapacityWaiter,
	openStreamWithWait,
} from "../streams/stream-open.js";
import { DEFAULT_LIMITS } from "../types/types-limits.js";
import type {
	QuicConnectionStats,
	SessionMetricsSnapshot,
} from "../types/types-metrics.js";
import type {
	BufferSource,
	ClientSession,
	StreamOpenOptions,
} from "../types/types-session.js";

type NodeStreamClass<T> = new (opts: {
	handleId: number;
	nativeHandle: unknown;
}) => T;

/** The Node stream `Stream` for an addon stream handle. */
function wrapNative<T>(
	Stream: NodeStreamClass<T>,
	nativeStream: { readonly id: number },
): T {
	return new Stream({
		handleId: nativeStream.id ?? 0,
		nativeHandle: nativeStream,
	});
}

/** @internal */
export class NativeClientSession implements ClientSession {
	#nativeHandle: NativeSessionHandle;
	#readyPromise: Promise<void>;
	#closedPromise: Promise<CloseInfo>;
	#closed = false;
	#requestedCloseInfo: CloseInfo | null = null;
	#strictW3CErrors: boolean;
	#streamOpenWaitTimeoutMs: number;
	#incomingDatagramsCache: AsyncIterable<Uint8Array> | null = null;
	#drainingPromise: Promise<void> | null = null;
	#idle: SessionIdleStreams;
	#streams: SessionStreams;

	constructor(
		nativeHandle: NativeSessionHandle,
		readyPromise: Promise<void>,
		closedPromise: Promise<CloseInfo>,
		strictW3CErrors = false,
		streamOpenWaitTimeoutMs = DEFAULT_LIMITS.backpressureTimeoutMs,
		/** Idle-stream metric and warning; off when omitted. */
		idle?: SessionIdleOptions,
	) {
		this.#idle = new SessionIdleStreams(nativeHandle, idle);
		this.#streams = new SessionStreams(this.#idle);
		this.#nativeHandle = nativeHandle;
		this.#readyPromise = readyPromise;
		this.#closedPromise = closedPromise.then((info) =>
			normalizeCloseInfo(info, this.#requestedCloseInfo ?? undefined),
		);
		this.#strictW3CErrors = strictW3CErrors;
		this.#streamOpenWaitTimeoutMs = streamOpenWaitTimeoutMs;
		const end = () => this.#endStreams();
		this.#closedPromise.then(end, end);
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
		return this.#nativeHandle.has0Rtt ?? false;
	}

	get accepted0Rtt(): boolean {
		return this.#nativeHandle.accepted0Rtt ?? false;
	}

	get handshakeConfirmed(): boolean {
		return this.#nativeHandle.handshakeConfirmed ?? true;
	}

	get ready(): Promise<void> {
		return this.#readyPromise;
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
		validateCloseInfo(info, this.#strictW3CErrors);
		if (!this.#closed) {
			this.#requestedCloseInfo = normalizeCloseInfo(info);
			flushClientClosesOnExit();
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
		this.#streams.end(this.#nativeHandle.connectionClosed?.());
		this.#idle.end();
	}

	drain(): void {
		if (!this.#closed) this.#nativeHandle.drain?.();
	}

	sendDatagram(data: BufferSource): Promise<void> {
		return sendNativeDatagram(
			this.#nativeHandle,
			this.#closed,
			data,
			this.#strictW3CErrors,
		);
	}

	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }> {
		return sendNativeDatagramBatch(
			this.#nativeHandle,
			this.#closed,
			datagrams,
			this.#strictW3CErrors,
		);
	}

	incomingDatagrams(): AsyncIterable<Uint8Array> {
		if (!this.#incomingDatagramsCache) {
			this.#incomingDatagramsCache = createIncomingDatagramIterator(
				this.#nativeHandle,
				() => this.#closed,
				datagramBatchSize,
				(err) => toWebTransportError(err, this.#strictW3CErrors),
			);
		}
		return this.#incomingDatagramsCache;
	}

	createBidirectionalStream(options?: StreamOpenOptions): Promise<Duplex> {
		return this.#open("bidi", options, BidiStream);
	}

	incomingBidirectionalStreams(): AsyncIterable<Duplex> {
		return this.#accept("bidi", BidiStream);
	}

	createUnidirectionalStream(options?: StreamOpenOptions): Promise<Writable> {
		return this.#open("uni", options, SendStream);
	}

	incomingUnidirectionalStreams(): AsyncIterable<Readable> {
		return this.#accept("uni", RecvStream);
	}

	/** Open a native stream (waiting for a slot under `waitUntilAvailable`)
	 * and hand it to the session as a `Stream`. */
	async #open<T extends SessionEndable & (Duplex | Writable)>(
		kind: "bidi" | "uni",
		options: StreamOpenOptions | undefined,
		Stream: NodeStreamClass<T>,
	): Promise<T> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const h = this.#nativeHandle;
		try {
			const nativeStream = await openStreamWithWait<
				NativeBidiStreamHandle | NativeSendStreamHandle
			>(
				this.#idle.reportRefusals(() =>
					(kind === "bidi" ? h.createBidiStream() : h.createUniStream()).then(
						unwrapNativeValue,
					),
				),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(h, kind) ??
					createPollingCapacityWaiter(() => this.#closed),
				this.#strictW3CErrors,
			);
			return adoptOpenedStream(
				() =>
					this.#streams.track(wrapNative(Stream, nativeStream), nativeStream),
				() => this.#closed,
			);
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	/** The peer's streams of `kind`, each handed to the session as a `Stream`. */
	async *#accept<T extends SessionEndable & (Duplex | Readable)>(
		kind: "bidi" | "uni",
		Stream: NodeStreamClass<T>,
	): AsyncIterable<T> {
		while (!this.#closed) {
			try {
				const h = this.#nativeHandle;
				const nativeStream:
					| NativeBidiStreamHandle
					| NativeRecvStreamHandle
					| null = await (kind === "bidi"
					? h.acceptBidiStream()
					: h.acceptUniStream());
				if (!nativeStream) break;
				yield this.#streams.track(
					wrapNative(Stream, nativeStream),
					nativeStream,
				);
			} catch (err) {
				if (isSessionCloseError(err)) break;
				throw toWebTransportError(err, this.#strictW3CErrors);
			}
		}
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

	/** @internal */
	_maxDatagramSize(): number | null {
		return typeof this.#nativeHandle.maxDatagramSize === "function"
			? this.#nativeHandle.maxDatagramSize()
			: null;
	}
}
