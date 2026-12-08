import type { UdpTransport } from "../wasm-relay.js";
import { drainEndpointTransmitsAndEvents } from "./endpoint-helpers.js";
import {
	formatAddr,
	type WasmModule,
	type WasmSessionEvents,
} from "./endpoint-types.js";

export class WasmEndpointBase {
	protected timer: ReturnType<typeof setTimeout> | null = null;
	protected closed = false;
	protected closing = false;
	protected datagramSendError = "";
	protected streamWriteError = "";
	protected pumping = false;
	protected pumpAgain = false;
	/** Reports an exception thrown by a user event callback during dispatch. */
	onError: ((err: unknown) => void) | null = null;
	/** Resolved on the next pump() — lets backpressured writers wake on real
	 * progress (inbound acks / timers) instead of a fixed busy-poll. */
	protected drainWaiters: Array<{
		fire: () => void;
		timer?: ReturnType<typeof setTimeout>;
	}> = [];

	protected constructor(
		protected wasm: WasmModule,
		protected udp: UdpTransport,
		protected eid: number,
		protected events: WasmSessionEvents = {},
	) {
		udp.onPacket((data, source) => {
			// Ignore packets that arrive after close(): the wasm-side endpoint
			// (this.eid) has been freed by wt_close_endpoint, so calling
			// wt_recv_packet on it would be a use-after-free on a freed/reused
			// eid. `closed` is set before the free, so this guard is race-safe.
			if (this.closed) return;
			// IPv6 sources must be bracketed or the Rust-side SocketAddr parse
			// fails closed as malformed source metadata.
			this.wasm.wt_recv_packet(this.eid, data, formatAddr(source));
			this.pump();
		});
		udp.onWritable?.(() => {
			if (!this.closed) this.pump();
		});
	}

	/**
	 * Create a new endpoint (allocates the wasm-side endpoint).
	 *
	 * SECURITY: a CLIENT endpoint created this way accepts ANY server
	 * certificate — use {@link createPinnedClient} for production clients.
	 */
	releaseHostReservation(token: number): boolean {
		if (this.closed || token <= 0) return false;
		const released = this.wasm.wt_release_host_reservation(this.eid, token);
		if (released) this.pump();
		return released;
	}

	takeLastError(): string {
		if (this.closed) return "";
		return this.wasm.wt_take_last_error(this.eid);
	}

	governorSnapshot(): string {
		if (this.closed) return "{}";
		return this.wasm.wt_governor_snapshot(this.eid);
	}

	waitForProgress(maxMs = 50): Promise<void> {
		if (this.closed) return Promise.resolve();
		return new Promise((resolve) => {
			let done = false;
			const waiter: {
				fire: () => void;
				timer?: ReturnType<typeof setTimeout>;
			} = {
				fire: () => {
					if (!done) {
						done = true;
						resolve();
					}
				},
			};
			waiter.timer = setTimeout(() => waiter.fire(), maxMs);
			this.drainWaiters.push(waiter);
		});
	}

	pump(): void {
		if (this.closed) return;
		if (this.pumping) {
			this.pumpAgain = true;
			return;
		}
		this.pumping = true;
		try {
			do {
				this.pumpAgain = false;
				this.pumpOnce();
			} while (this.pumpAgain && !this.closed);
		} finally {
			this.pumping = false;
		}
	}

	private pumpOnce(): void {
		if (this.closed) return;
		drainEndpointTransmitsAndEvents(
			this.wasm,
			this.eid,
			this.udp,
			this.events,
			(token) => this.releaseHostReservation(token),
			this.onError,
		);
		if (this.drainWaiters.length > 0) {
			const waiters = this.drainWaiters;
			this.drainWaiters = [];
			for (const w of waiters) {
				if (w.timer !== undefined) clearTimeout(w.timer);
				w.fire();
			}
		}
		this.reschedule();
	}

	private reschedule(): void {
		if (this.timer) {
			clearTimeout(this.timer);
			this.timer = null;
		}
		if (this.closed) return;
		const ms = this.wasm.wt_next_timeout_ms(this.eid);
		if (ms >= 0) {
			this.timer = setTimeout(
				() => {
					if (this.closed) return;
					this.wasm.wt_handle_timeout(this.eid);
					this.pump();
				},
				Math.max(0, ms),
			);
		}
	}

	/** Close ONE connection (CONNECTION_CLOSE to the peer); others unaffected. */
	closeConn(conn: number, code = 0, reason = ""): void {
		// Guard like every other op: after close() freed the eid, calling
		// wt_close_conn on it is a use-after-free. Reachable via
		// WasmWebTransport.close() → session.close() → mgr.closeSession().
		if (this.closed) return;
		this.wasm.wt_close_conn(this.eid, conn, code, reason);
		this.pump();
	}

	/** Begin deterministic teardown while reservation-release calls remain valid. */
	beginClose(): void {
		if (this.closed || this.closing) return;
		this.closing = true;
		// Gracefully CONNECTION_CLOSE every live connection and flush those
		// frames to the wire before dropping the wasm-side state.
		this.wasm.wt_close_all(this.eid, 0, "endpoint closed");
		this.pump();
	}

	/** Finish teardown after the manager has released every retained payload. */
	finishClose(): void {
		if (this.closed) return;
		if (!this.closing) this.beginClose();
		this.closed = true;
		if (this.timer) clearTimeout(this.timer);
		// Release any parked writers so their promises settle (writes will fail).
		const waiters = this.drainWaiters;
		this.drainWaiters = [];
		for (const w of waiters) {
			if (w.timer !== undefined) clearTimeout(w.timer);
			w.fire();
		}
		this.wasm.wt_close_endpoint(this.eid);
	}

	close(): void {
		this.beginClose();
		this.finishClose();
	}
}
