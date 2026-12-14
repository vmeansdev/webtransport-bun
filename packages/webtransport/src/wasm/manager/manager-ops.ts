import {
	WasmEndpoint,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
} from "../endpoint/endpoint.js";
import {
	E_HANDSHAKE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SESSION_CLOSED,
	E_STREAM_RESET,
	WebTransportError,
} from "../../shared/errors.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import {
	type WasmNormalizedEndpointOptions,
	wasmOperationError,
} from "../options-defaults.js";
import { sessionKey } from "./reservations.js";
import type { WasmSession } from "../session/session.js";

export function makeManagedEndpoint(params: {
	wasm: WasmModule;
	udp: UdpTransport;
	isServer: boolean;
	addr: string;
	peerAddr: string;
	options: WasmNormalizedEndpointOptions;
	events: WasmSessionEvents;
	certHashesBase64?: string;
	caPem?: string;
}): WasmEndpoint {
	const constructorOptions: WasmEndpointConstructorOptions = params.options;
	if (!params.isServer && params.caPem !== undefined) {
		return WasmEndpoint.createCaVerifiedClient(
			params.wasm,
			params.udp,
			params.addr,
			params.peerAddr,
			params.caPem,
			constructorOptions,
			params.events,
		);
	}
	if (!params.isServer && params.certHashesBase64 !== undefined) {
		return WasmEndpoint.createPinnedClient(
			params.wasm,
			params.udp,
			params.addr,
			params.peerAddr,
			params.certHashesBase64,
			constructorOptions,
			params.events,
		);
	}
	return WasmEndpoint.create(
		params.wasm,
		params.udp,
		params.isServer,
		params.addr,
		params.peerAddr,
		constructorOptions,
		params.events,
	);
}

export type LogEmitter = {
	emitLog(type: string, fields?: Record<string, unknown>): void;
};

export function logIfLimitOrRateLimited(
	logger: LogEmitter,
	context: string,
	error: WebTransportError,
): void {
	if (error.code === E_RATE_LIMITED) {
		logger.emitLog("rate_limited", { context, detail: error.message });
	} else if (error.code === E_LIMIT_EXCEEDED) {
		logger.emitLog("limit_exceeded", { context, detail: error.message });
	}
}

export interface SendErrorHost extends LogEmitter {
	readonly endpoint: WasmEndpoint;
	readonly sessionBook: { readonly sessions: Map<string, WasmSession> };
}

export function mapDatagramSendError(
	host: SendErrorHost,
	conn: number,
	sessionId: bigint,
	detail: string,
): WebTransportError {
	const error = wasmOperationError(
		detail,
		host.sessionBook.sessions.has(sessionKey(conn, sessionId))
			? E_QUEUE_FULL
			: E_SESSION_CLOSED,
		"datagram send failed because the queue or session is unavailable",
	);
	logIfLimitOrRateLimited(host, "sendDatagram", error);
	return error;
}

export function computeEffectiveMaxDatagramSize(
	host: { readonly endpoint: WasmEndpoint },
	conn: number,
	sessionId: bigint,
	configured: number,
): number {
	const effective = host.endpoint.maxDatagramSize(conn, sessionId);
	return Number.isSafeInteger(effective) && effective >= 0
		? Math.min(configured, effective)
		: configured;
}

export function mapStreamWriteError(
	host: SendErrorHost,
	conn: number,
	sessionId?: bigint,
): WebTransportError {
	const open =
		sessionId === undefined
			? [...host.sessionBook.sessions.values()].some((s) => s.conn === conn)
			: host.sessionBook.sessions.has(sessionKey(conn, sessionId));
	const error = wasmOperationError(
		host.endpoint.takeStreamWriteError(),
		open ? E_STREAM_RESET : E_SESSION_CLOSED,
		"stream write failed because the stream or session is closed",
	);
	logIfLimitOrRateLimited(host, "streamWrite", error);
	return error;
}

export async function openAdditionalWasmSession(params: {
	endpoint: WasmEndpoint;
	options: WasmNormalizedEndpointOptions;
	sessions: Map<string, WasmSession>;
	ensureSession: (conn: number, sessionId: bigint) => WasmSession;
	logger: LogEmitter;
	conn: number;
}): Promise<WasmSession> {
	const sid = params.endpoint._allocateSession(params.conn);
	if (sid === null) {
		const err = wasmOperationError(
			params.endpoint.takeLastError(),
			E_SESSION_CLOSED,
			`openSession failed on conn ${params.conn}`,
		);
		logIfLimitOrRateLimited(params.logger, "open_session", err);
		throw err;
	}
	const key = sessionKey(params.conn, sid);
	const session = params.ensureSession(params.conn, sid);
	const timeoutMs = params.options.limits.handshakeTimeoutMs;
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		// The first pump can establish or refuse the CONNECT synchronously.
		params.endpoint.pump();
		await Promise.race([
			session.ready,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => {
					reject(
						new WebTransportError(
							E_HANDSHAKE_TIMEOUT,
							`${E_HANDSHAKE_TIMEOUT}: secondary session open timed out after ${timeoutMs}ms`,
						),
					);
				}, timeoutMs);
			}),
		]);
		return session;
	} catch (err) {
		// An engine refusal already retired this session. On a host timeout,
		// retire it before cancelling: closeSession() can pump late events.
		if (params.sessions.delete(key)) {
			session._markClosed({}, err instanceof Error ? err.message : String(err));
			params.endpoint.closeSession(params.conn, sid, 0, "");
		}
		if (err instanceof WebTransportError) {
			logIfLimitOrRateLimited(params.logger, "open_session", err);
		}
		throw err;
	} finally {
		if (timer !== undefined) clearTimeout(timer);
	}
}
