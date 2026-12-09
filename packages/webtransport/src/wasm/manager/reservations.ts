import { E_HANDSHAKE_TIMEOUT } from "../../shared/errors.js";
import {
	createW3CMappedError,
	withW3CBrowserName,
} from "../../shared/options/w3c-client-options.js";
import type { WasmTransportManager } from "./manager.js";
import type { WasmSession } from "../session/session.js";

/**
 * Opaque ownership of one payload already charged to the Rust governor.
 * Queues move this object with the payload and release it exactly once when
 * the library no longer retains that payload.
 */
export interface WasmPayloadReservation {
	readonly bytes: number;
	readonly released: boolean;
	release(): boolean;
}

export type RetainedPayload = {
	data: Uint8Array;
	reservation?: WasmPayloadReservation;
};

export type RetainedStreamPayload = RetainedPayload & { fin: boolean };

export type ReservationDeliveryOptions = {
	/** @internal The callback assumes ownership and must release on dequeue/drop. */
	retainReservation?: boolean;
	/**
	 * @internal The consumer is a library wrapper (a W3C stream, a sink) that
	 * reports the application's own reads and handovers, so delivering to it
	 * is not application activity (`streamsIdle`).
	 */
	wrapped?: boolean;
};

export function accountedReservationBytes(
	data: Uint8Array,
	reservation?: WasmPayloadReservation,
	fin = false,
): number {
	if (fin && data.length === 0) {
		return reservation?.bytes ?? 0;
	}
	return Math.max(1, reservation?.bytes ?? data.length);
}

/**
 * Hand queued payloads to `deliver` in order. When one delivery throws, the
 * payloads after it are released, not left charged, and the error rethrown.
 */
export function deliverQueued<T extends RetainedPayload>(
	items: readonly T[],
	deliver: (item: T) => void,
): void {
	for (let index = 0; index < items.length; index += 1) {
		const item = items[index];
		if (!item) continue;
		try {
			deliver(item);
		} catch (error) {
			for (const pending of items.slice(index + 1)) {
				pending.reservation?.release();
			}
			throw error;
		}
	}
}

/**
 * Settle with `operation`, or reject once `ms` pass. The operation is left to
 * finish (or not) on its own; its late result is ignored.
 */
export function withTicketStoreBound<T>(
	operation: Promise<T>,
	ms: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const bound = new Promise<never>((_, reject) => {
		timer = setTimeout(
			() => reject(new Error(`${label} did not settle within ${ms}ms`)),
			ms,
		);
	});
	return Promise.race([operation, bound]).finally(() => {
		if (timer) clearTimeout(timer);
	});
}

export function sessionKey(conn: number, sessionId: bigint): string {
	return `${conn}:${sessionId}`;
}

/** Placeholder session id for a client connect before SessionEstablished. */
export const PENDING_SESSION_ID = -1n;

/** A wasm JSON counter snapshot; a malformed or missing one reads as empty. */
export function parseCounterSnapshot(
	read: () => string,
): Record<string, number | undefined> {
	try {
		return JSON.parse(read()) as Record<string, number | undefined>;
	} catch {
		return {};
	}
}

/**
 * Grace beyond the configured handshake deadline before the host gives up on
 * its own. The wasm endpoint enforces the real deadline and reports the precise
 * failure; this fallback only covers a stalled pump, where `ready` would
 * otherwise stay pending forever.
 */
const HANDSHAKE_STALL_GRACE_MS = 500;

/**
 * Await the client handshake, applying the strict W3C name to whatever the
 * backend reports. Connect failures reach the caller before any facade wraps
 * the session, so this is where a strict wasm client gets browser-style names.
 */
export async function awaitClientReady(
	session: WasmSession,
	mgr: WasmTransportManager,
	strictW3CErrors?: boolean,
): Promise<void> {
	const timeoutMs =
		mgr.options.limits.handshakeTimeoutMs + HANDSHAKE_STALL_GRACE_MS;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let stalled = false;
	try {
		await Promise.race([
			session.ready,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => {
					stalled = true;
					reject(
						createW3CMappedError(
							E_HANDSHAKE_TIMEOUT,
							`E_HANDSHAKE_TIMEOUT: connect stalled with no endpoint progress after ${timeoutMs}ms`,
							strictW3CErrors,
						),
					);
				}, timeoutMs);
			}),
		]);
	} catch (error) {
		if (stalled) {
			// This connection has its own conn id even on a pooled manager, so
			// closing it strands no sibling session. The abandoned `ready` is
			// observed here so its later rejection cannot go unhandled.
			session.ready.catch(() => {});
			session.close();
		}
		throw withW3CBrowserName(error, strictW3CErrors);
	} finally {
		if (timer) clearTimeout(timer);
	}
}
