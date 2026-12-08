import type { WasmEndpoint } from "../backend-wasm.js";
import { E_LIMIT_EXCEEDED, type WebTransportError } from "../errors.js";
import { logIfLimitOrRateLimited } from "./manager-ops.js";
import type { WasmNormalizedEndpointOptions } from "./options-defaults.js";
import {
	parseCounterSnapshot,
	type WasmPayloadReservation,
} from "./reservations.js";

export interface ReservationOwner {
	_releaseHostReservation(reservation: ManagerHostReservation): boolean;
}

export class ManagerHostReservation implements WasmPayloadReservation {
	private isReleased = false;

	constructor(
		private readonly manager: ReservationOwner,
		readonly conn: number,
		readonly stream: number | undefined,
		readonly token: number,
		readonly bytes: number,
		/** Owning session for datagram payloads; streams resolve via their map. */
		readonly sessionId: bigint | undefined = undefined,
	) {}

	get released(): boolean {
		return this.isReleased;
	}

	release(): boolean {
		if (this.isReleased) return false;
		this.isReleased = true;
		return this.manager._releaseHostReservation(this);
	}
}

/**
 * Owns one wasm endpoint and routes its events to per-connection sessions and
 * per-handle streams. Used for both the client (single session) and server
 * (one session per accepted connection) facades.
 */

export interface ReservationBookHost {
	readonly endpoint: WasmEndpoint;
	readonly options: WasmNormalizedEndpointOptions;
	readonly streamSessionIds: Map<number, { conn: number; sessionId: bigint }>;
	readonly closeStarted: boolean;
	readonly sessions: Map<string, { conn: number; sessionId: bigint }>;
	readonly streams: Map<number, unknown>;
	readonly onCallbackError: ((err: unknown) => void) | null;
	emitLog(type: string, fields?: Record<string, unknown>): void;
}

export class ManagerReservationBook {
	readonly hostReservations = new Set<ManagerHostReservation>();
	hostQueuedBytesGlobal = 0;
	readonly hostQueuedBytesPerSession = new Map<number, number>();
	readonly hostQueuedBytesPerStream = new Map<number, number>();
	hostResourceError = "";
	closeResourceSnapshot: ReturnType<
		ManagerReservationBook["_currentResourceSnapshot"]
	> | null = null;

	constructor(private readonly host: ReservationBookHost) {}

	/** @internal Adopt, without copying, a Rust reservation transferred to JS. */
	_adoptHostReservation(
		conn: number,
		stream: number | undefined,
		token: number,
		bytes: number,
		fin = false,
		sessionId?: bigint,
	): WasmPayloadReservation | undefined {
		const accountedBytes = fin && bytes === 0 ? 0 : Math.max(1, bytes);
		const nextGlobal = this.hostQueuedBytesGlobal + accountedBytes;
		const nextSession =
			(this.hostQueuedBytesPerSession.get(conn) ?? 0) + accountedBytes;
		const nextStream =
			stream === undefined
				? 0
				: (this.hostQueuedBytesPerStream.get(stream) ?? 0) + accountedBytes;
		let error = "";
		if (nextGlobal > this.host.options.limits.maxQueuedBytesGlobal) {
			error = "E_QUEUE_FULL: maxQueuedBytesGlobal reached";
		} else if (
			nextSession > this.host.options.limits.maxQueuedBytesPerSession
		) {
			error = "E_QUEUE_FULL: maxQueuedBytesPerSession reached";
		} else if (
			stream !== undefined &&
			nextStream > this.host.options.limits.maxQueuedBytesPerStream
		) {
			error = "E_QUEUE_FULL: maxQueuedBytesPerStream reached";
		}
		if (error) {
			this.host.endpoint.releaseHostReservation(token);
			this._reportResourceError(new Error(error));
			return undefined;
		}

		const reservation = new ManagerHostReservation(
			this,
			conn,
			stream,
			token,
			accountedBytes,
			sessionId,
		);
		this.hostReservations.add(reservation);
		this.hostQueuedBytesGlobal = nextGlobal;
		this.hostQueuedBytesPerSession.set(conn, nextSession);
		if (stream !== undefined)
			this.hostQueuedBytesPerStream.set(stream, nextStream);
		return reservation;
	}

	/** @internal Release the one Rust token and all mirrored host counters. */
	_releaseHostReservation(reservation: ManagerHostReservation): boolean {
		if (!this.hostReservations.delete(reservation)) return false;
		this.hostQueuedBytesGlobal = Math.max(
			0,
			this.hostQueuedBytesGlobal - reservation.bytes,
		);
		this._decrementHostBytes(
			this.hostQueuedBytesPerSession,
			reservation.conn,
			reservation.bytes,
		);
		if (reservation.stream !== undefined) {
			this._decrementHostBytes(
				this.hostQueuedBytesPerStream,
				reservation.stream,
				reservation.bytes,
			);
		}
		return this.host.endpoint.releaseHostReservation(reservation.token);
	}

	/** @internal Surface a stable host-side governor failure. */
	_reportResourceError(error: unknown): void {
		this.hostResourceError =
			error instanceof Error ? error.message : String(error);
		this.host.onCallbackError?.(error);
	}

	/** Return and clear the latest stable host-governor diagnostic. */
	takeResourceError(): string {
		const error = this.hostResourceError;
		this.hostResourceError = "";
		return error;
	}

	/** @internal Emit a `limit`/`rate_limit` log event for E_LIMIT_EXCEEDED/E_RATE_LIMITED errors. */

	resourceSnapshot(): {
		hostReservationsActive: number;
		hostQueuedBytesGlobal: number;
		rustQueuedBytesGlobal: number;
		rustHostTokensActive: number;
	} {
		return this.closeResourceSnapshot ?? this._currentResourceSnapshot();
	}

	_currentResourceSnapshot() {
		let rust: { queuedBytesGlobal?: number; hostTokensActive?: number } = {};
		try {
			rust = JSON.parse(this.host.endpoint.governorSnapshot());
		} catch {
			// A malformed diagnostic snapshot must not break teardown.
		}
		return {
			hostReservationsActive: this.hostReservations.size,
			hostQueuedBytesGlobal: this.hostQueuedBytesGlobal,
			rustQueuedBytesGlobal: rust.queuedBytesGlobal ?? 0,
			rustHostTokensActive: rust.hostTokensActive ?? 0,
		};
	}

	private _decrementHostBytes(
		map: Map<number, number>,
		key: number,
		bytes: number,
	): void {
		const next = (map.get(key) ?? 0) - bytes;
		if (next <= 0) map.delete(key);
		else map.set(key, next);
	}

	_releaseConnectionHostReservations(conn: number): void {
		for (const reservation of [...this.hostReservations]) {
			if (reservation.conn === conn) reservation.release();
		}
	}

	/**
	 * Release the retained inbound bytes owned by one closing session. Stream
	 * reservations follow their stream's session; datagram reservations are only
	 * connection-scoped, so they drop once the last session on that connection
	 * is gone. Call after the session has left {@link sessions} but before its
	 * stream ids are unmapped.
	 */
	_releaseSessionHostReservations(conn: number, sessionId: bigint): void {
		for (const reservation of [...this.hostReservations]) {
			if (this._reservationBelongsTo(reservation, conn, sessionId)) {
				reservation.release();
			}
		}
	}

	/**
	 * Whether one retained payload is owned by the given session. A stream
	 * reservation follows its stream's session; a datagram reservation carries
	 * its owning session id from the delivery event, so per-session accounting
	 * stays exact even when sibling sessions share the connection. The sibling
	 * fallback only covers reservations adopted without a session id.
	 */
	private _reservationBelongsTo(
		reservation: ManagerHostReservation,
		conn: number,
		sessionId: bigint,
	): boolean {
		if (reservation.conn !== conn) return false;
		if (reservation.stream === undefined) {
			if (reservation.sessionId !== undefined) {
				return reservation.sessionId === sessionId;
			}
			return ![...this.host.sessions.values()].some(
				(s) => s.conn === conn && s.sessionId !== sessionId,
			);
		}
		return (
			this.host.streamSessionIds.get(reservation.stream)?.sessionId ===
			sessionId
		);
	}

	/**
	 * @internal Bytes currently retained by one session's inbound queues. This
	 * is the same reservation accounting the governor enforces limits against,
	 * so queue depth never drifts from what actually holds memory.
	 */
	_sessionQueuedBytes(conn: number, sessionId: bigint): number {
		let total = 0;
		for (const reservation of this.hostReservations) {
			if (this._reservationBelongsTo(reservation, conn, sessionId)) {
				total += reservation.bytes;
			}
		}
		return total;
	}
}
