import { E_QUEUE_FULL, WebTransportError } from "../../shared/errors.js";
import type { WasmTransportManager } from "../manager/manager.js";
import { DATAGRAM_BUDGET_FULL } from "../manager/manager-datagram-waiters.js";
import { mapDatagramSendError } from "../manager/manager-ops.js";
import type { WasmSession } from "./session.js";

/** One session's datagram send path and its datagram counters. */
export class SessionDatagrams {
	inCount = 0;
	outCount = 0;
	/** Inbound datagrams dropped above the endpoint, for getStats(). */
	droppedCount = 0;

	constructor(
		private readonly mgr: WasmTransportManager,
		private readonly session: WasmSession,
	) {}

	/** Send `data`, already checked to belong to an open session. */
	async send(data: Uint8Array): Promise<void> {
		if (data.byteLength > this.session.maxDatagramSize) {
			this.mgr.emitLog("limit_exceeded", {
				context: "sendDatagram",
				detail: "maxDatagramSize exceeded",
			});
			// The code and bare message native reports for the same refusal.
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		}
		// A server send made while others wait goes behind them, as on native.
		const behind =
			this.mgr.isServer && this.mgr.datagramWaiters.has(this.session);
		if (!behind && this.trySend(data)) return;
		// As on native: a server send waits for the byte budget, a client send
		// fails at once.
		if (!this.mgr.isServer)
			throw new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL);
		// The caller may reuse its buffer once this call yields.
		return this.mgr.datagramWaiters.await(this.session, data.slice());
	}

	/**
	 * Send `data` now. False when the queued-byte budget cannot fit it; any
	 * other refusal throws.
	 */
	trySend(data: Uint8Array): boolean {
		const { conn, sessionId } = this.session;
		if (!this.mgr.endpoint.sendDatagram(conn, sessionId, data)) {
			const detail = this.mgr.endpoint.takeDatagramSendError();
			if (detail.startsWith(DATAGRAM_BUDGET_FULL)) return false;
			throw mapDatagramSendError(this.mgr, conn, sessionId, detail);
		}
		this.outCount += 1;
		this.mgr._recordDatagramOut();
		return true;
	}

	recordIn(): void {
		this.inCount += 1;
		this.mgr._recordDatagramIn();
	}

	recordDropped(): void {
		this.droppedCount += 1;
		this.mgr._recordDatagramDropped();
	}
}
