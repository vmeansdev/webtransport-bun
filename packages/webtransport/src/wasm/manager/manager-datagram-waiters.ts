import {
	E_BACKPRESSURE_TIMEOUT,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../shared/errors.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";

/** Prefix of the engine's refusal of a datagram the byte budget cannot fit. */
export const DATAGRAM_BUDGET_FULL = "E_WOULD_BLOCK";

/** The session side of a parked send: try it again now. */
export type DatagramSender = {
	/** False when the byte budget still cannot fit `data`; any other refusal throws. */
	_trySendDatagram(data: Uint8Array): boolean;
};

export interface DatagramWaitersHost {
	readonly options: WasmNormalizedEndpointOptions;
	recordBackpressureWait(): void;
	recordBackpressureTimeout(): void;
}

/** A server datagram send parked until the byte budget can fit it. */
type DatagramWaiter = {
	session: DatagramSender;
	data: Uint8Array;
	resolve: () => void;
	reject: (error: Error) => void;
	timer: ReturnType<typeof setTimeout> | undefined;
};

/** Server datagram sends parked until the engine's byte budget fits them. */
export class DatagramWaiters {
	private waiters = new Set<DatagramWaiter>();
	/** Payload bytes parked in {@link waiters}, per session. */
	private bytesWaiting = new Map<DatagramSender, number>();
	/** Parked sends in {@link waiters}, per session. */
	private waiterCount = new Map<DatagramSender, number>();
	private retryScheduled = false;

	constructor(private readonly host: DatagramWaitersHost) {}

	/** Whether `session` has a server send parked. */
	has(session: DatagramSender): boolean {
		return this.waiterCount.has(session);
	}

	/**
	 * Park a server send until the byte budget fits it, like native: it
	 * counts one wait, is retried whenever budget is released, a datagram is
	 * sent or the send ahead of it leaves, and rejects with
	 * E_BACKPRESSURE_TIMEOUT once `backpressureTimeoutMs` passes. A session's
	 * parked sends go out in call order: only the first one still waiting is
	 * tried. Nothing is reserved while parked; the waiter holds its own copy of
	 * the payload, and the parked payload bytes of one session stay within
	 * `maxQueuedBytesPerSession`: a send past that fails with E_QUEUE_FULL at
	 * once and counts no wait.
	 */
	await(session: DatagramSender, data: Uint8Array): Promise<void> {
		const limits = this.host.options.limits;
		const waiting = (this.bytesWaiting.get(session) ?? 0) + data.byteLength;
		if (waiting > limits.maxQueuedBytesPerSession) {
			return Promise.reject(new WebTransportError(E_QUEUE_FULL, E_QUEUE_FULL));
		}
		this.bytesWaiting.set(session, waiting);
		this.waiterCount.set(session, (this.waiterCount.get(session) ?? 0) + 1);
		this.host.recordBackpressureWait();
		return new Promise<void>((resolve, reject) => {
			const waiter: DatagramWaiter = {
				session,
				data,
				resolve,
				reject,
				timer: undefined,
			};
			waiter.timer = setTimeout(() => {
				this.unpark(waiter);
				// The send behind it may fit where this one did not.
				this.wake();
				this.host.recordBackpressureTimeout();
				reject(
					new WebTransportError(E_BACKPRESSURE_TIMEOUT, E_BACKPRESSURE_TIMEOUT),
				);
			}, limits.backpressureTimeoutMs);
			this.waiters.add(waiter);
		});
	}

	/** Reject the parked sends of `session` (every session when omitted). */
	reject(session?: DatagramSender): void {
		for (const waiter of this.waiters) {
			if (session && waiter.session !== session) continue;
			this.unpark(waiter);
			waiter.reject(new WebTransportError(E_SESSION_CLOSED, E_SESSION_CLOSED));
		}
	}

	/** Retry the parked sends once the current call stack unwinds. */
	wake(): void {
		if (this.waiters.size === 0 || this.retryScheduled) return;
		this.retryScheduled = true;
		queueMicrotask(() => {
			this.retryScheduled = false;
			this.retry();
		});
	}

	private unpark(waiter: DatagramWaiter): void {
		this.waiters.delete(waiter);
		clearTimeout(waiter.timer);
		const waiting =
			(this.bytesWaiting.get(waiter.session) ?? 0) - waiter.data.byteLength;
		if (waiting > 0) this.bytesWaiting.set(waiter.session, waiting);
		else this.bytesWaiting.delete(waiter.session);
		const count = (this.waiterCount.get(waiter.session) ?? 0) - 1;
		if (count > 0) this.waiterCount.set(waiter.session, count);
		else this.waiterCount.delete(waiter.session);
	}

	private retry(): void {
		// Insertion order is call order; a session's first send that still does
		// not fit holds the ones behind it.
		const blocked = new Set<DatagramSender>();
		for (const waiter of this.waiters) {
			if (blocked.has(waiter.session)) continue;
			let sent: boolean;
			try {
				sent = waiter.session._trySendDatagram(waiter.data);
			} catch (error) {
				this.unpark(waiter);
				waiter.reject(error as Error);
				continue;
			}
			if (!sent) {
				blocked.add(waiter.session);
				continue;
			}
			this.unpark(waiter);
			waiter.resolve();
		}
	}
}
