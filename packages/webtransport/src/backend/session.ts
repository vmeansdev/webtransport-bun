import { E_SESSION_CLOSED } from "../errors.js";
import type { WtCloseInfo } from "../shared.js";
import type { SessionMetricsSnapshot } from "../types.js";
import { wasmOperationError } from "./options-defaults.js";
import {
	accountedReservationBytes,
	type ReservationDeliveryOptions,
	type RetainedPayload,
	type WasmPayloadReservation,
} from "./reservations.js";
import { WasmSessionBase } from "./session-base.js";
import type { WasmStream } from "./stream.js";

/** A WebTransport session (one QUIC connection) through the wasm facade. */
export class WasmSession extends WasmSessionBase {
	onDatagram(
		cb: (data: Uint8Array, reservation?: WasmPayloadReservation) => void,
		options: ReservationDeliveryOptions = {},
	): void {
		this.datagramCb = cb;
		this.datagramCbRetainsReservation = options.retainReservation === true;
		const datagrams = this.datagramQueue;
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		for (let index = 0; index < datagrams.length; index += 1) {
			const item = datagrams[index];
			if (!item) continue;
			try {
				this._deliverDatagram(item);
			} catch (error) {
				for (const pending of datagrams.slice(index + 1)) {
					pending.reservation?.release();
				}
				throw error;
			}
		}
	}

	/**
	 * @internal Count one inbound datagram dropped above the session (for
	 * example by the W3C facade's bounded queue) in the manager's
	 * `datagramsDropped`. Internal-stability: not part of the public contract.
	 */
	recordDatagramDropped(): void {
		this.mgr._recordDatagramDropped();
	}

	metricsSnapshot(): SessionMetricsSnapshot {
		return {
			datagramsIn: this.datagramsInCount,
			datagramsOut: this.datagramsOutCount,
			streamsActive: this.mgr._activeStreamCount(this.conn, this.sessionId),
			// Retained bytes, not cumulative traffic: use the same reservation
			// accounting the governor charges limits against.
			queuedBytes: this.mgr._sessionQueuedBytes(this.conn, this.sessionId),
		};
	}

	createBidirectionalStream(): WasmStream {
		this.assertOpen("create a bidirectional stream");
		return this.mgr.openStream(this, true);
	}
	createUnidirectionalStream(): WasmStream {
		this.assertOpen("create a unidirectional stream");
		return this.mgr.openStream(this, false);
	}
	onIncomingStream(cb: (stream: WasmStream) => void): void {
		this.incomingCb = cb;
		for (const s of this.incomingQueue) cb(s);
		this.incomingQueue = [];
	}

	/** @internal */
	_markEstablished(): void {
		if (!this.established) {
			this.established = true;
			this.resolveReady();
		}
	}
	/** @internal The peer sent WT_DRAIN_SESSION. */
	_markDraining(): void {
		this.resolveDraining();
	}
	/** @internal */
	_markClosed(info: WtCloseInfo, errorDetail = ""): void {
		if (!this.isClosed) {
			this.isClosed = true;
			// A session that closed without ever draining still leaves the
			// closing phase behind it; never leave `draining` pending.
			this.resolveDraining();
			this._dropRetained();
			if (!this.established) {
				const error = wasmOperationError(
					errorDetail ||
						`${E_SESSION_CLOSED}: connection closed before session established (code ${info.code ?? 0})`,
					E_SESSION_CLOSED,
					"connection closed before session established",
				);
				this.rejectReady(error);
				this.rejectClosed(error);
				return;
			}
			const local = this.localCloseInfo;
			this.resolveClosed(
				local
					? {
							code: local.code ?? info.code,
							reason: local.reason ?? info.reason,
						}
					: info,
			);
		}
	}
	/** @internal */
	_pushDatagram(
		data: Uint8Array,
		reservation?: WasmPayloadReservation,
	): boolean {
		this.datagramsInCount += 1;
		this.mgr._recordDatagramIn();
		const retained = { data, reservation };
		if (this.datagramCb) {
			this._deliverDatagram(retained);
			return true;
		}
		const nextBytes =
			this.datagramQueuedBytes + accountedReservationBytes(data, reservation);
		if (nextBytes > this.mgr.options.limits.maxQueuedBytesPerSession) {
			reservation?.release();
			this.mgr.emitLog("limit_exceeded", {
				context: "pushDatagram",
				detail: "maxQueuedBytesPerSession reached",
			});
			this.mgr._reportResourceError(
				new Error("E_QUEUE_FULL: maxQueuedBytesPerSession reached"),
			);
			this.mgr._recordDatagramDropped();
			return false;
		}
		this.datagramQueue.push(retained);
		this.datagramQueuedBytes = nextBytes;
		return true;
	}
	/** @internal */
	_pushIncomingStream(stream: WasmStream): void {
		if (this.incomingCb) {
			this.incomingCb(stream);
			return;
		}
		const queuedOfKind = this.incomingQueue.filter(
			(candidate) => candidate.bidi === stream.bidi,
		).length;
		const limit = stream.bidi
			? this.mgr.options.limits.maxStreamsPerSessionBidi
			: this.mgr.options.limits.maxStreamsPerSessionUni;
		if (queuedOfKind >= limit) {
			stream.stop(0);
			if (stream.bidi) stream.reset(0);
			const limitName = stream.bidi
				? "maxStreamsPerSessionBidi"
				: "maxStreamsPerSessionUni";
			this.mgr.emitLog("limit_exceeded", {
				context: "pushIncomingStream",
				detail: `${limitName} reached`,
			});
			this.mgr._reportResourceError(
				new Error(`E_LIMIT_EXCEEDED: ${limitName} reached`),
			);
			return;
		}
		this.incomingQueue.push(stream);
	}

	/** @internal Release payloads/streams never handed to an application. */
	_dropRetained(): void {
		for (const item of this.datagramQueue) item.reservation?.release();
		this.datagramQueue = [];
		this.datagramQueuedBytes = 0;
		// The manager owns and tears down the underlying handles; the session must
		// still drop its pre-subscribe references so a user-held closed session
		// cannot retain every incoming stream object indefinitely.
		this.incomingQueue = [];
	}

	private _deliverDatagram(item: RetainedPayload): void {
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
