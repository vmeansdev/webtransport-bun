import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";
import {
	accountedReservationBytes,
	deliverQueued,
	type ReservationDeliveryOptions,
	type RetainedPayload,
	type WasmPayloadReservation,
} from "../manager/reservations.js";
import type { WasmSessionIdle } from "./session-idle.js";
import type { WasmStream } from "./stream.js";

/** What the inbound queues need from the owning manager. */
export interface SessionInboundHost {
	readonly options: WasmNormalizedEndpointOptions;
	emitLog(type: string, fields?: Record<string, unknown>): void;
	_reportResourceError(error: unknown): void;
}

/** Inbound datagram and incoming-stream queues of one session. */
export class SessionInboundQueues {
	private datagramCb:
		| ((data: Uint8Array, reservation?: WasmPayloadReservation) => void)
		| null = null;
	private datagramCbRetainsReservation = false;
	private datagramQueue: RetainedPayload[] = [];
	private datagramQueuedBytes = 0;
	private incomingCb: ((stream: WasmStream) => void) | null = null;
	/** The incoming callback is a wrapper that hands streams out itself. */
	private incomingWrapped = false;
	private incomingQueue: WasmStream[] = [];

	constructor(
		private readonly host: SessionInboundHost,
		/** Counts dropped datagrams; learns of each stream handed out. */
		private readonly session: {
			recordDatagramDropped(): void;
			readonly _idle: Pick<WasmSessionIdle, "handOut">;
		},
	) {}

	onDatagram(
		cb: (data: Uint8Array, reservation?: WasmPayloadReservation) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.datagramCb = cb;
		this.datagramCbRetainsReservation = options.retainReservation === true;
		const datagrams = this.datagramQueue;
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		deliverQueued(datagrams, (item) => this.deliverDatagram(item));
	}

	pushDatagram(retained: RetainedPayload): boolean {
		const { data, reservation } = retained;
		if (this.datagramCb) {
			this.deliverDatagram(retained);
			return true;
		}
		const nextBytes =
			this.datagramQueuedBytes + accountedReservationBytes(data, reservation);
		if (nextBytes > this.host.options.limits.maxQueuedBytesPerSession) {
			reservation?.release();
			this.host.emitLog("limit_exceeded", {
				context: "pushDatagram",
				detail: "maxQueuedBytesPerSession reached",
			});
			this.host._reportResourceError(
				new Error("E_QUEUE_FULL: maxQueuedBytesPerSession reached"),
			);
			this.session.recordDatagramDropped();
			return false;
		}
		this.datagramQueue.push(retained);
		this.datagramQueuedBytes = nextBytes;
		return true;
	}

	onIncomingStream(cb: (stream: WasmStream) => void, wrapped: boolean): void {
		this.incomingCb = cb;
		this.incomingWrapped = wrapped;
		// Each stream leaves the queue before its delivery: a throwing callback
		// must neither strand the streams behind it nor see one twice.
		const errors: unknown[] = [];
		for (
			let stream = this.incomingQueue.shift();
			stream;
			stream = this.incomingQueue.shift()
		) {
			try {
				this.deliverIncoming(stream);
			} catch (error) {
				errors.push(error);
			}
		}
		if (errors.length === 1) throw errors[0];
		if (errors.length > 1)
			throw new AggregateError(errors, "onIncomingStream callback threw");
	}

	pushIncomingStream(stream: WasmStream): void {
		if (this.incomingCb) {
			this.deliverIncoming(stream);
			return;
		}
		const queuedOfKind = this.incomingQueue.filter(
			(candidate) => candidate.bidi === stream.bidi,
		).length;
		const limit = stream.bidi
			? this.host.options.limits.maxStreamsPerSessionBidi
			: this.host.options.limits.maxStreamsPerSessionUni;
		if (queuedOfKind >= limit) {
			stream.stop(0);
			if (stream.bidi) stream.reset(0);
			const limitName = stream.bidi
				? "maxStreamsPerSessionBidi"
				: "maxStreamsPerSessionUni";
			this.host.emitLog("limit_exceeded", {
				context: "pushIncomingStream",
				detail: `${limitName} reached`,
			});
			this.host._reportResourceError(
				new Error(`E_LIMIT_EXCEEDED: ${limitName} reached`),
			);
			return;
		}
		this.incomingQueue.push(stream);
	}

	/** Release payloads/streams never handed to an application. */
	dropRetained(): void {
		for (const item of this.datagramQueue) item.reservation?.release();
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		// The manager owns and tears down the underlying handles; the session must
		// still drop its pre-subscribe references so a user-held closed session
		// cannot retain every incoming stream object indefinitely.
		this.incomingQueue = [];
	}

	private deliverIncoming(stream: WasmStream): void {
		if (this.incomingWrapped) {
			this.incomingCb?.(stream);
			return;
		}
		this.session._idle.handOut(stream);
		// A peer stream opens paused, its bytes held in the transport and
		// charged to no budget, until the application takes it. Resumed
		// first, so a callback that pauses it keeps it paused.
		stream.resume();
		this.incomingCb?.(stream);
	}

	private deliverDatagram(item: RetainedPayload): void {
		const callback = this.datagramCb;
		if (!callback) return;
		if (this.datagramCbRetainsReservation) {
			try {
				callback(item.data, item.reservation);
			} catch (error) {
				item.reservation?.release();
				throw error;
			}
			return;
		}
		try {
			callback(item.data);
		} finally {
			item.reservation?.release();
		}
	}
}
