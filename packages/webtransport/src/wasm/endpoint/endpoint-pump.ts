import type { UdpTransport } from "../transport/wasm-relay.js";
import {
	drainEndpointTransmitsAndEvents,
	flushEndpointTransmits,
} from "./endpoint-helpers.js";
import {
	formatAddr,
	type WasmModule,
	type WasmSessionEvents,
} from "./endpoint-types.js";

type ProgressWaiter = {
	fire: () => void;
	timer: ReturnType<typeof setTimeout>;
	since: number;
};

export class EndpointPump {
	private timer: ReturnType<typeof setTimeout> | null = null;
	closed = false;
	closing = false;
	private pumping = false;
	private pumpAgain = false;
	/** A pump since the head waiter last woke may have made progress for it. */
	private wakeWaiters = false;
	/**
	 * Writers parked on send capacity, longest without progress first. A pump
	 * that may have made progress wakes only the first; a writer that then
	 * gets bytes in pumps again, which wakes the next, and one that gets none
	 * stops the chain. Waking every parked writer on every pump cost 64
	 * concurrent writers about 320k zero-byte writes (each a pump of its own)
	 * for 16 MiB, half the JS thread, and the writers that got no turn waited
	 * past backpressureTimeoutMs.
	 */
	private drainWaiters: ProgressWaiter[] = [];
	private heldReleases: number[] | null = null;

	constructor(
		private wasm: WasmModule,
		private udp: UdpTransport,
		private eid: number,
		private events: WasmSessionEvents,
		private onError: () => ((err: unknown) => void) | null,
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
	 * Hold host releases until `beginClose()`: a release frees budget, and the
	 * engine would pull the datagrams waiting in the transport into sessions
	 * that are closing, counting them received and dropped. Native drops them
	 * with the connection, uncounted.
	 */
	holdReleases(): void {
		this.heldReleases ??= [];
	}

	releaseHostReservation(token: number): boolean {
		if (this.closed || token <= 0) return false;
		if (this.heldReleases) {
			this.heldReleases.push(token);
			return true;
		}
		const released = this.wasm.wt_release_host_reservation(this.eid, token);
		if (released) this.pump();
		return released;
	}

	/**
	 * Park until a pump wakes this writer or `maxMs` passes. `since` is when
	 * the writer last got bytes in: it keeps its place ahead of writers that
	 * did so later, so one that wakes on its own timer and still gets nothing
	 * is not sent to the back.
	 */
	waitForProgress(maxMs = 50, since = performance.now()): Promise<void> {
		if (this.closed) return Promise.resolve();
		return new Promise((resolve) => {
			const waiter: ProgressWaiter = {
				since,
				fire: () => {
					clearTimeout(waiter.timer);
					resolve();
				},
				timer: setTimeout(() => {
					const at = this.drainWaiters.indexOf(waiter);
					if (at >= 0) this.drainWaiters.splice(at, 1);
					resolve();
				}, maxMs),
			};
			let at = this.drainWaiters.length;
			while (at > 0 && this.drainWaiters[at - 1]!.since > since) at--;
			this.drainWaiters.splice(at, 0, waiter);
		});
	}

	/**
	 * Drain transmits and events. `wakeWaiters: false` for a pump that made
	 * no progress a parked writer could use (a write that wrote nothing):
	 * waking from it, two parked writers woke each other through microtasks
	 * forever and starved the event loop of the packets they waited for.
	 */
	pump(wakeWaiters = true): void {
		if (this.closed) return;
		if (wakeWaiters) this.wakeWaiters = true;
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
			this.onError(),
			() => this.closed,
		);
		const wake = this.wakeWaiters;
		this.wakeWaiters = false;
		if (wake) this.drainWaiters.shift()?.fire();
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

	beginClose(): void {
		if (this.closed || this.closing) return;
		this.closing = true;
		// Gracefully CONNECTION_CLOSE every live connection and flush those
		// frames to the wire before dropping the wasm-side state.
		this.wasm.wt_close_all(this.eid, 0, "endpoint closed");
		const held = this.heldReleases ?? [];
		this.heldReleases = null;
		for (const token of held)
			this.wasm.wt_release_host_reservation(this.eid, token);
		// Sent here, not through pump(): a close from inside an event callback
		// finds a pump already running, which would defer the send past
		// finishClose() freeing the endpoint.
		flushEndpointTransmits(this.wasm, this.eid, this.udp);
		this.pump();
	}

	finishClose(): void {
		if (this.closed) return;
		if (!this.closing) this.beginClose();
		this.closed = true;
		if (this.timer) clearTimeout(this.timer);
		// Release any parked writers so their promises settle (writes will fail).
		const waiters = this.drainWaiters;
		this.drainWaiters = [];
		for (const w of waiters) w.fire();
		this.wasm.wt_close_endpoint(this.eid);
	}
}
