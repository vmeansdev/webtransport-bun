import type { StreamActivity } from "../../shared/stream-idle.js";
import {
	accountedReservationBytes,
	deliverQueued,
	type ReservationDeliveryOptions,
	type RetainedStreamPayload,
	type WasmPayloadReservation,
} from "../manager/reservations.js";

export type StreamDataCallback = (
	data: Uint8Array,
	fin: boolean,
	reservation?: WasmPayloadReservation,
) => void;

/**
 * The receive half's consumer and the payloads that arrived before it
 * subscribed, each holding its reservation until delivered or dropped.
 */
export class StreamRecvQueue {
	private dataCb: StreamDataCallback | null = null;
	private retainsReservation = false;
	private wrapped = false;
	private buffered: RetainedStreamPayload[] = [];
	private bufferedBytes = 0;
	private stopped = false;

	constructor(private readonly activity: StreamActivity) {}

	get subscribed(): boolean {
		return this.dataCb !== null;
	}

	subscribe(cb: StreamDataCallback, options: ReservationDeliveryOptions): void {
		this.dataCb = cb;
		this.retainsReservation = options.retainReservation === true;
		this.wrapped = options.wrapped === true;
		if (!this.wrapped) this.activity.touch();
		const buffered = this.buffered;
		this.buffered = [];
		this.bufferedBytes = 0;
		deliverQueued(buffered, (item) => this.deliver(item));
	}

	/** Buffer for a later subscriber; releases `item` and returns false past `maxBytes`. */
	buffer(item: RetainedStreamPayload, maxBytes: number): boolean {
		const nextBytes =
			this.bufferedBytes +
			accountedReservationBytes(item.data, item.reservation, item.fin);
		if (nextBytes > maxBytes) {
			item.reservation?.release();
			return false;
		}
		this.buffered.push(item);
		this.bufferedBytes = nextBytes;
		return true;
	}

	/** The application stopped the half: nothing more reaches it. */
	stop(): void {
		this.stopped = true;
		this.drop();
	}

	/** Release every buffered payload; true if the peer's FIN was among them. */
	drop(): boolean {
		const hadFin = this.buffered.at(-1)?.fin === true;
		for (const item of this.buffered) item.reservation?.release();
		this.buffered = [];
		this.bufferedBytes = 0;
		return hadFin;
	}

	// INVARIANT (double-release safety): when a callback throws, the release
	// here runs first and the rethrow then reaches dispatchDecodedWasmEvent's
	// catch, which releases the same RAW token id again. That second release is
	// a safe no-op ONLY because both happen synchronously in the same dispatch
	// — no wt_poll_event (and thus no Rust-side token allocation) can interleave,
	// so the id cannot yet have been reused for a different live reservation.
	// (Rust reuses freed token ids; see wasm/endpoint/endpoint.ts dispatchDecodedWasmEvent.)
	deliver(item: RetainedStreamPayload): void {
		const callback = this.dataCb;
		if (!callback) return;
		// stop() from an earlier callback of the same replay.
		if (this.stopped) {
			item.reservation?.release();
			return;
		}
		if (!this.wrapped) this.activity.touch();
		if (this.retainsReservation) {
			try {
				callback(item.data, item.fin, item.reservation);
			} catch (error) {
				item.reservation?.release();
				throw error;
			}
			return;
		}
		try {
			callback(item.data, item.fin);
		} finally {
			item.reservation?.release();
		}
	}
}
