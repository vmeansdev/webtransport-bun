import type { WasmSession } from "./backend.js";
import { toUint8Array } from "./buffer-source.js";
import { E_SESSION_CLOSED, WebTransportError } from "./errors.js";
import { type SendPolicy, SendScheduler } from "./send-scheduler.js";
import type { WebTransportCloseInfo } from "./types.js";
import {
	createW3CMappedError,
	validateW3CClientOptions,
	type W3CCongestionControl,
	type W3CDatagramsReadableType,
	withW3CBrowserName,
} from "./w3c-client-options.js";
import {
	createDatagramReadable,
	createDatagramWritable,
	DATAGRAM_QUEUE_MAX_BYTES,
	DATAGRAM_QUEUE_MAX_ITEMS,
} from "./wasm/wt-datagrams.js";
import { wireWasmIncomingStreams } from "./wasm/wt-incoming.js";
import {
	openStreamWithWait,
	type StreamOpenOptions,
	type WasmWebTransportOptions,
	WasmWebTransportSendGroup,
	type WebTransportBidirectionalStream,
	type WebTransportDatagramDuplexStream,
} from "./wasm/wt-open.js";
import { streamWritable, toBidi } from "./wasm/wt-streams.js";

export {
	DATAGRAM_QUEUE_MAX_BYTES,
	DATAGRAM_QUEUE_MAX_ITEMS,
	type WasmWebTransportOptions,
	WasmWebTransportSendGroup,
	type WebTransportBidirectionalStream,
	type WebTransportDatagramDuplexStream,
};

/** Presents a `WasmSession` through the W3C `WebTransport` contract. */
export class WasmWebTransport {
	/** Static: QUIC/WebTransport always supports unreliable delivery. */
	static readonly supportsReliableOnly = false;

	readonly ready: Promise<void>;
	readonly closed: Promise<WebTransportCloseInfo>;
	readonly draining: Promise<undefined>;
	readonly datagrams: WebTransportDatagramDuplexStream;
	readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	readonly incomingUnidirectionalStreams: ReadableStream<
		ReadableStream<Uint8Array>
	>;
	private resolveDraining!: () => void;
	readonly #congestionControl: W3CCongestionControl;
	readonly #strictW3CErrors: boolean;
	readonly #sendGroupBytes = new Map<number, number>();
	readonly #sendScheduler = new SendScheduler();
	#nextSendGroupId = 1;

	constructor(
		private readonly session: WasmSession,
		options: WasmWebTransportOptions = {},
	) {
		validateW3CClientOptions(options, options.strictW3CErrors);
		this.#congestionControl = options.congestionControl ?? "default";
		this.#strictW3CErrors = options.strictW3CErrors === true;
		const datagramsReadableType: W3CDatagramsReadableType =
			options.datagramsReadableType ?? "default";

		this.ready = session.ready;
		this.draining = new Promise<undefined>((resolve) => {
			this.resolveDraining = () => resolve(undefined);
		});

		this.closed = session.closed
			.then((info) => ({
				closeCode: info.code,
				reason: info.reason,
			}))
			.catch((err) => {
				throw this.#mapError(err);
			});

		const datagrams = createDatagramReadable(session, datagramsReadableType);
		const self = this;
		const defaultPolicy: SendPolicy = { groupId: 0, sendOrder: 0 };
		const dWritable = createDatagramWritable(this, defaultPolicy);

		this.datagrams = {
			readable: datagrams.readable,
			writable: dWritable,
			createWritable(options?: {
				sendGroup?: unknown | null;
				sendOrder?: number;
			}) {
				const policy = self._resolveSendPolicy(options);
				return createDatagramWritable(self, policy);
			},
			get maxDatagramSize() {
				return session.maxDatagramSize;
			},
		};

		const incoming = wireWasmIncomingStreams(
			session,
			this.closed,
			datagrams,
			this.#strictW3CErrors,
			(err) => this.#mapError(err),
		);
		this.incomingBidirectionalStreams = incoming.incomingBidirectionalStreams;
		this.incomingUnidirectionalStreams = incoming.incomingUnidirectionalStreams;
		// The peer's WT_DRAIN_SESSION is the real wire signal. The close-based
		// resolution stays as a fallback so a peer that never drains cannot
		// leave a consumer awaiting `draining` forever.
		session.draining.then(this.resolveDraining, this.resolveDraining);
		this.closed.then(this.resolveDraining, this.resolveDraining);
	}

	/** Effective congestion control mode (preference; wired in Phase 2 to quinn). */
	get congestionControl(): W3CCongestionControl {
		return this.#congestionControl;
	}

	createSendGroup(): WasmWebTransportSendGroup {
		return WasmWebTransportSendGroup._create(this, this.#nextSendGroupId++);
	}

	/** @internal */
	_resolveSendPolicy(options?: {
		sendOrder?: number;
		sendGroup?: unknown | null;
	}): SendPolicy {
		const sendOrder = options?.sendOrder ?? 0;
		if (!Number.isInteger(sendOrder)) {
			throw new TypeError("sendOrder must be an integer");
		}
		let groupId = 0;
		if (options?.sendGroup != null) {
			if (!(options.sendGroup instanceof WasmWebTransportSendGroup)) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			if (options.sendGroup._getTransport() !== this) {
				throw new DOMException(
					"sendGroup belongs to another transport",
					"InvalidStateError",
				);
			}
			groupId = options.sendGroup._getId();
		}
		return { groupId, sendOrder };
	}

	/** @internal */
	_recordSendGroupBytes(groupId: number, bytes: number): void {
		this.#sendGroupBytes.set(
			groupId,
			(this.#sendGroupBytes.get(groupId) ?? 0) + bytes,
		);
	}

	/** @internal */
	_getSendGroupStats(id: number): {
		bytesSent?: number;
		bytesAcknowledged?: number;
	} {
		return { bytesSent: this.#sendGroupBytes.get(id) ?? 0 };
	}

	/** @internal */
	async _sendDatagramWithPolicy(
		source: Uint8Array,
		policy: SendPolicy,
	): Promise<void> {
		// Outside the try: a non-BufferSource is a TypeError, not a session error.
		const chunk = toUint8Array(source);
		try {
			await this.#sendScheduler.enqueue(policy, async () => {
				// W3C: a datagram larger than maxDatagramSize is discarded and
				// the write resolves, so the writable stays usable.
				if (chunk.byteLength > this.session.maxDatagramSize) return;
				await this.session.sendDatagram(chunk);
				this._recordSendGroupBytes(policy.groupId, chunk.byteLength);
			});
		} catch (error) {
			// Backend errors reach the app through the W3C facade, so they carry
			// the same browser-style names strict native clients see (E_QUEUE_FULL
			// under send pressure becomes QuotaExceededError).
			throw this.#mapError(error);
		}
	}

	close(info?: WebTransportCloseInfo): void {
		this.resolveDraining();
		this.session.close({ code: info?.closeCode, reason: info?.reason });
	}

	/**
	 * W3C WebTransportConnectionStats subset backed by quinn Connection::stats.
	 */
	async getStats(): Promise<{
		bytesSent: number;
		bytesReceived: number;
		packetsSent: number;
		packetsReceived: number;
		datagrams: {
			droppedIncoming: number;
			expiredIncoming: number;
			expiredOutgoing: number;
			lostOutgoing: number;
		};
	}> {
		return this.session.connectionStats();
	}

	async createBidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<WebTransportBidirectionalStream> {
		const policy = this._resolveSendPolicy(options);
		const stream = await openStreamWithWait(
			() => this.session.createBidirectionalStream(),
			options,
			this.session.backpressureTimeoutMs,
			() => this.session.isClosingOrClosed,
			this.#strictW3CErrors,
		);
		return toBidi(
			stream,
			this.#strictW3CErrors,
			this.#sendScheduler,
			policy,
			(bytes) => this._recordSendGroupBytes(policy.groupId, bytes),
		);
	}

	async createUnidirectionalStream(
		options?: StreamOpenOptions,
	): Promise<WritableStream<Uint8Array>> {
		const policy = this._resolveSendPolicy(options);
		const stream = await openStreamWithWait(
			() => this.session.createUnidirectionalStream(),
			options,
			this.session.backpressureTimeoutMs,
			() => this.session.isClosingOrClosed,
			this.#strictW3CErrors,
		);
		return streamWritable(stream, this.#sendScheduler, policy, (bytes) =>
			this._recordSendGroupBytes(policy.groupId, bytes),
		);
	}

	#mapError(error: unknown): WebTransportError {
		if (error instanceof WebTransportError) {
			return withW3CBrowserName(
				error,
				this.#strictW3CErrors,
			) as WebTransportError;
		}
		return createW3CMappedError(
			E_SESSION_CLOSED,
			error instanceof Error ? error.message : String(error),
			this.#strictW3CErrors,
		);
	}
}

/** Validate W3C options without constructing a session (parity selector tests). */
export function validateWasmWebTransportOptions(
	options: WasmWebTransportOptions = {},
): void {
	validateW3CClientOptions(options, options.strictW3CErrors);
}
