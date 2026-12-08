import type { Duplex, Readable, Writable } from "node:stream";
import { normalizeCloseInfo, validateCloseInfo } from "../close-info.js";
import {
	E_SESSION_CLOSED,
	unwrapNativeValue,
	WebTransportError,
} from "../errors.js";
import {
	BidiStream,
	RecvStream,
	SendStream,
	SessionStreams,
} from "../streams.js";
import type { CloseInfo, ErrorCode } from "../types.js";
import type { NativeSessionHandle } from "./addon-types.js";
import {
	createIncomingDatagramIterator,
	datagramBatchSize,
} from "./datagrams.js";
import { isSessionCloseError, toWebTransportError } from "./error-helpers.js";
import {
	flushClientClosesOnExit,
	raceDrainingWithClosed,
	sendNativeDatagram,
	sendNativeDatagramBatch,
} from "./session-common.js";
import {
	adoptOpenedStream,
	boundNativeCapacityWait,
	createPollingCapacityWaiter,
	openStreamWithWait,
} from "./stream-open.js";
import { DEFAULT_LIMITS } from "./types-limits.js";
import type {
	QuicConnectionStats,
	SessionMetricsSnapshot,
} from "./types-metrics.js";
import type {
	BufferSource,
	ClientSession,
	StreamOpenOptions,
} from "./types-session.js";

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
	#streams = new SessionStreams();

	constructor(
		nativeHandle: NativeSessionHandle,
		readyPromise: Promise<void>,
		closedPromise: Promise<CloseInfo>,
		strictW3CErrors = false,
		streamOpenWaitTimeoutMs = DEFAULT_LIMITS.backpressureTimeoutMs,
	) {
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

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Duplex> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		try {
			const nativeStream = (await openStreamWithWait(
				() => this.#nativeHandle.createBidiStream().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, "bidi") ??
					createPollingCapacityWaiter(() => this.#closed),
				this.#strictW3CErrors,
			)) as any;
			return adoptOpenedStream(
				() =>
					this.#streams.track(
						new BidiStream({
							handleId: nativeStream?.id ?? 0,
							nativeHandle: nativeStream,
						}),
						nativeStream,
					),
				() => this.#closed,
			);
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	async *incomingBidirectionalStreams(): AsyncIterable<Duplex> {
		while (!this.#closed) {
			try {
				const nativeStream = await this.#nativeHandle.acceptBidiStream();
				if (!nativeStream) break;
				yield this.#streams.track(
					new BidiStream({
						handleId: nativeStream?.id ?? 0,
						nativeHandle: nativeStream,
					}),
					nativeStream,
				);
			} catch (err) {
				if (isSessionCloseError(err)) break;
				throw toWebTransportError(err, this.#strictW3CErrors);
			}
		}
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<Writable> {
		if (this.#closed)
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		try {
			const nativeStream = (await openStreamWithWait(
				() => this.#nativeHandle.createUniStream().then(unwrapNativeValue),
				options,
				this.#streamOpenWaitTimeoutMs,
				() => this.#closed,
				boundNativeCapacityWait(this.#nativeHandle, "uni") ??
					createPollingCapacityWaiter(() => this.#closed),
				this.#strictW3CErrors,
			)) as any;
			return adoptOpenedStream(
				() =>
					this.#streams.track(
						new SendStream({
							handleId: nativeStream?.id ?? 0,
							nativeHandle: nativeStream,
						}),
						nativeStream,
					),
				() => this.#closed,
			);
		} catch (err) {
			throw toWebTransportError(err, this.#strictW3CErrors);
		}
	}

	async *incomingUnidirectionalStreams(): AsyncIterable<Readable> {
		while (!this.#closed) {
			try {
				const nativeStream = await this.#nativeHandle.acceptUniStream();
				if (!nativeStream) break;
				yield this.#streams.track(
					new RecvStream({
						handleId: nativeStream?.id ?? 0,
						nativeHandle: nativeStream,
					}),
					nativeStream,
				);
			} catch (err) {
				if (isSessionCloseError(err)) break;
				throw toWebTransportError(err, this.#strictW3CErrors);
			}
		}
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

	/** @internal */
	_maxDatagramSize(): number | null {
		return typeof this.#nativeHandle.maxDatagramSize === "function"
			? this.#nativeHandle.maxDatagramSize()
			: null;
	}
}
