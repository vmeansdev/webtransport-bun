import type { WasmEndpoint } from "../endpoint/endpoint.js";
import { E_INVALID_ARGUMENT, E_SESSION_CLOSED } from "../../shared/errors.js";
import type { WtCloseInfo } from "../../shared/shared.js";
import { type LogEmitter, openAdditionalWasmSession } from "./manager-ops.js";
import {
	type WasmNormalizedEndpointOptions,
	wasmOperationError,
} from "../options-defaults.js";
import { PENDING_SESSION_ID, sessionKey } from "./reservations.js";
import type { WasmSession } from "../session/session.js";

export interface ManagerSessionsHost extends LogEmitter {
	readonly endpoint: WasmEndpoint;
	readonly options: WasmNormalizedEndpointOptions;
}

/** Sessions tracked on one endpoint, and the connection-level calls that create or end them. */
export class ManagerSessions {
	readonly sessions = new Map<string, WasmSession>();
	readonly failedPendingOpens = new Map<string, string>();
	readonly liveClientConns = new Set<number>();

	constructor(
		private readonly host: ManagerSessionsHost,
		private readonly createSession: (
			conn: number,
			sessionId: bigint,
			maxDatagramSize: number,
		) => WasmSession,
	) {}

	ensure(conn: number, sessionId: bigint): WasmSession {
		const key = sessionKey(conn, sessionId);
		let s = this.sessions.get(key);
		if (!s) {
			s = this.createSession(
				conn,
				sessionId,
				this.host.options.limits.maxDatagramSize,
			);
			this.sessions.set(key, s);
		}
		return s;
	}

	connect(authority: string): WasmSession {
		const { endpoint } = this.host;
		const conn = endpoint.connect(authority);
		if (conn <= 0) {
			// wt_connect returns a non-positive sentinel for a closed endpoint,
			// server endpoint, or rejected params. No
			// Rust connection exists, so `ready` would hang. Fail it eagerly.
			const detail = endpoint.takeLastError();
			this.host.emitLog("handshake_failed", { stage: "connectClient", detail });
			// A refusal of the connect parameters says so in its prefix; keep
			// the code and the message in agreement.
			throw wasmOperationError(
				detail,
				detail.startsWith(`${E_INVALID_ARGUMENT}:`)
					? E_INVALID_ARGUMENT
					: E_SESSION_CLOSED,
				"wasm connect failed because the endpoint rejected the connection",
			);
		}
		this.liveClientConns.add(conn);
		return this.ensure(conn, PENDING_SESSION_ID);
	}

	open(conn: number): Promise<WasmSession> {
		return openAdditionalWasmSession({
			endpoint: this.host.endpoint,
			options: this.host.options,
			sessions: this.sessions,
			failedPendingOpens: this.failedPendingOpens,
			ensureSession: (c, sid) => this.ensure(c, sid),
			logger: this.host,
			conn,
		});
	}

	drain(session: WasmSession): boolean {
		if (session.sessionId === PENDING_SESSION_ID) return false;
		return this.host.endpoint.drainSession(session.conn, session.sessionId);
	}

	close(session: WasmSession, info?: WtCloseInfo): void {
		const { endpoint } = this.host;
		if (session.sessionId === PENDING_SESSION_ID) {
			endpoint.closeConn(session.conn, info?.code ?? 0, info?.reason ?? "");
			return;
		}
		endpoint.closeSession(
			session.conn,
			session.sessionId,
			info?.code ?? 0,
			info?.reason ?? "",
		);
	}
}
