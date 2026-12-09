import type { WasmEndpoint } from "../endpoint/endpoint.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";
import { sessionKey, type WasmPayloadReservation } from "./reservations.js";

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
		/** The session the engine charged these bytes to. */
		readonly sessionId: bigint,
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
export interface ReservationBookHost {
	readonly endpoint: WasmEndpoint;
	readonly options: WasmNormalizedEndpointOptions;
	readonly streamRegistry: {
		readonly owners: Map<number, { conn: number; sessionId: bigint }>;
	};
	readonly onCallbackError: ((err: unknown) => void) | null;
	_wakeDatagramWaiters(): void;
}

export class ManagerReservationBook {
	readonly hostReservations = new Set<ManagerHostReservation>();
	hostQueuedBytesGlobal = 0;
	/** Keyed by {@link sessionKey}: each session has its own budget, as on native. */
	readonly hostQueuedBytesPerSession = new Map<string, number>();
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
		const owner =
			sessionId ??
			(stream === undefined
				? undefined
				: this.host.streamRegistry.owners.get(stream)?.sessionId);
		if (owner === undefined) {
			// The engine charged these bytes to a session; without knowing which,
			// the mirror cannot account them, so fail closed.
			this.host.endpoint.releaseHostReservation(token);
			this._reportResourceError(
				new Error("E_INTERNAL: payload reservation without a session"),
			);
			return undefined;
		}
		const ownerKey = sessionKey(conn, owner);
		const nextGlobal = this.hostQueuedBytesGlobal + accountedBytes;
		const nextSession =
			(this.hostQueuedBytesPerSession.get(ownerKey) ?? 0) + accountedBytes;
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
			owner,
		);
		this.hostReservations.add(reservation);
		this.hostQueuedBytesGlobal = nextGlobal;
		this.hostQueuedBytesPerSession.set(ownerKey, nextSession);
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
			sessionKey(reservation.conn, reservation.sessionId),
			reservation.bytes,
		);
		if (reservation.stream !== undefined) {
			this._decrementHostBytes(
				this.hostQueuedBytesPerStream,
				reservation.stream,
				reservation.bytes,
			);
		}
		const released = this.host.endpoint.releaseHostReservation(
			reservation.token,
		);
		this.host._wakeDatagramWaiters();
		return released;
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

	private _decrementHostBytes<K>(
		map: Map<K, number>,
		key: K,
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
	 * Release the retained inbound bytes charged to one closing session; its
	 * siblings on the same connection keep theirs.
	 */
	_releaseSessionHostReservations(conn: number, sessionId: bigint): void {
		for (const reservation of [...this.hostReservations]) {
			if (this._reservationBelongsTo(reservation, conn, sessionId)) {
				reservation.release();
			}
		}
	}

	/** Whether one retained payload is charged to the given session. */
	private _reservationBelongsTo(
		reservation: ManagerHostReservation,
		conn: number,
		sessionId: bigint,
	): boolean {
		return reservation.conn === conn && reservation.sessionId === sessionId;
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
