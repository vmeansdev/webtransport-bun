import {
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_SESSION_CLOSED,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "../../shared/errors.js";
import type { UdpAddr } from "../transport/wasm-relay.js";

/**
 * How a wasm client decides to trust the server: pin by SHA-256(DER), or
 * verify the chain against caller-supplied CA roots. Exactly one applies.
 */
export type WasmClientTrust =
	| { certHashesBase64: string; caPem?: never }
	| { caPem: string; certHashesBase64?: never };

const WASM_TLS_REFUSAL_CODES: readonly ErrorCode[] = [
	E_TLS,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_UNSUPPORTED_ARGUMENT,
	E_SESSION_CLOSED,
	E_INTERNAL,
];

/**
 * The code a wasm TLS refusal carries as its `E_*:` message prefix, or
 * `undefined` when it has none. The Rust side picks the code by cause:
 * `E_TLS` for unusable certificate/key/CA material, `E_INVALID_ARGUMENT` for a
 * malformed request, `E_LIMIT_EXCEEDED` for an SNI map over its entry cap,
 * `E_UNSUPPORTED_ARGUMENT` when the endpoint cannot do it.
 */
export function wasmTlsRefusalCode(message: string): ErrorCode | undefined {
	return WASM_TLS_REFUSAL_CODES.find(
		(code) => message === code || message.startsWith(`${code}:`),
	);
}

/**
 * Map a wasm endpoint-construction failure onto native's codes (a bad `caPem`
 * is E_TLS, an unreadable option E_INVALID_ARGUMENT, anything else E_INTERNAL).
 */
export function clientConstructionError(
	error: string | undefined,
): WebTransportError {
	const message = error ?? "unknown error";
	const code = wasmTlsRefusalCode(message) ?? E_INTERNAL;
	return new WebTransportError(
		code as ErrorCode,
		message.startsWith("E_") ? message : `${code}: ${message}`,
	);
}

/**
 * Host-facing ticket persistence for WASM 0-RTT. Snapshot the input view
 * when put is called. Each read returns independent bytes. Only one take
 * may consume a stored ticket.
 */
export interface TicketStoreHost {
	get(key: string): Promise<Uint8Array | null>;
	put(key: string, ticket: Uint8Array): Promise<void>;
	/** Consume and remove a ticket (anti-replay). */
	take(key: string): Promise<Uint8Array | null>;
}

/** Process-local TicketStoreHost with take-once semantics. */
export class MemoryTicketStoreHost implements TicketStoreHost {
	private readonly map = new Map<string, Uint8Array>();

	async get(key: string): Promise<Uint8Array | null> {
		const value = this.map.get(key);
		return value ? new Uint8Array(value) : null;
	}

	async put(key: string, ticket: Uint8Array): Promise<void> {
		this.map.set(key, new Uint8Array(ticket));
	}

	async take(key: string): Promise<Uint8Array | null> {
		const value = this.map.get(key);
		if (!value) return null;
		this.map.delete(key);
		return new Uint8Array(value);
	}
}

export const TEXT_DECODER = new TextDecoder();

/**
 * Format a UdpAddr the way Rust's `SocketAddr` Display/parse expects:
 * IPv6 hosts are bracketed (`[::1]:443`), IPv4/hostnames are bare.
 */
export function formatAddr(addr: UdpAddr): string {
	return addr.address.includes(":")
		? `[${addr.address}]:${addr.port}`
		: `${addr.address}:${addr.port}`;
}

/**
 * Parse a SocketAddr Display string ("ip:port") into an address/port pair.
 * Splits on the LAST ':' so IPv6 (e.g. "[::1]:443") works; surrounding brackets
 * are stripped from the host.
 */
export function parseDest(dest: string): UdpAddr {
	const i = dest.lastIndexOf(":");
	const host = dest.slice(0, i);
	const port = Number(dest.slice(i + 1));
	const address =
		host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
	return { address, port };
}

/**
 * The raw wasm-bindgen ABI (`wt_*` functions) of the module built by
 * crates/wasm/build-wasm.sh, typed structurally so the package does not
 * hard-depend on generated artifacts. Obtain one from `loadWasmModule()` or
 * `loadWasmWebModule()` and pass it on; do not call its functions.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export interface WasmModule {
	wt_new_endpoint(isServer: boolean, addr: string, peerAddr: string): number;
	wt_new_endpoint_with_options(configJson: string): string;
	wt_connect(eid: number, authority: string): number;
	wt_recv_packet(eid: number, data: Uint8Array, source: string): void;
	wt_poll_transmits(eid: number): Uint8Array;
	wt_next_timeout_ms(eid: number): number;
	wt_handle_timeout(eid: number): void;
	wt_poll_event(eid: number): Uint8Array | undefined;
	wt_release_host_reservation(eid: number, token: number): boolean;
	wt_take_last_error(eid: number): string;
	wt_governor_snapshot(eid: number): string;
	wt_send_datagram(
		eid: number,
		conn: number,
		sessionId: bigint | number,
		data: Uint8Array,
	): boolean;
	wt_max_datagram_size(
		eid: number,
		conn: number,
		sessionId: bigint | number,
	): number;
	wt_open_stream(
		eid: number,
		conn: number,
		sessionId: bigint | number,
		bidi: boolean,
	): number;
	/** `wt_open_stream` retried while waiting for a slot; counts no refusal. */
	wt_retry_open_stream(
		eid: number,
		conn: number,
		sessionId: bigint | number,
		bidi: boolean,
	): number;
	wt_open_session(eid: number, conn: number): number;
	wt_close_session(
		eid: number,
		conn: number,
		sessionId: bigint | number,
		code: number,
		reason: string,
	): boolean;
	wt_drain_session(
		eid: number,
		conn: number,
		sessionId: bigint | number,
	): boolean;
	wt_stream_write(eid: number, stream: number, data: Uint8Array): number;
	wt_stream_pause(eid: number, stream: number): void;
	wt_stream_resume(eid: number, stream: number): void;
	wt_stream_finish(eid: number, stream: number): void;
	wt_stream_reset(eid: number, stream: number, code: number): void;
	wt_stream_stop(eid: number, stream: number, code: number): void;
	wt_conn_has_0rtt(eid: number, conn: number): boolean;
	wt_conn_accepted_0rtt(eid: number, conn: number): boolean;
	wt_conn_handshake_confirmed?(eid: number, conn: number): boolean;
	wt_conn_stats(eid: number, conn: number, sessionId: bigint): string;
	/** Optional: absent on wasm packages built before the `peer` accessor landed. */
	wt_conn_peer?(eid: number, conn: number): string;
	wt_tls_snapshot?(eid: number): string;
	wt_update_tls?(eid: number, configJson: string): string;
	wt_enable_0rtt(eid: number): boolean;
	wt_dump_client_ticket(eid: number, serverName: string): Uint8Array;
	wt_import_client_ticket(
		eid: number,
		serverName: string,
		blob: Uint8Array,
	): boolean;
	wt_new_client(
		addr: string,
		peerAddr: string,
		certHashesBase64: string,
	): string;
	wt_new_client_with_options(configJson: string): string;
	wt_close_conn(eid: number, conn: number, code: number, reason: string): void;
	wt_close_all(eid: number, code: number, reason: string): void;
	wt_close_endpoint(eid: number): void;
	wt_generate_cert(
		commonName: string,
		validityDays: number,
		notBeforeUnix: number,
	): string;
	wt_new_server(
		addr: string,
		peerAddr: string,
		commonName: string,
		validityDays: number,
		notBeforeUnix: number,
	): string;
	wt_new_server_with_options(configJson: string): string;
}

/**
 * The engine's per-event callbacks a {@link WasmEndpoint} delivers to its host.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export interface WasmSessionEvents {
	onConnected?: (conn: number) => void;
	onEstablished?: (conn: number, sessionId: bigint) => void;
	onDatagram?: (
		conn: number,
		sessionId: bigint,
		data: Uint8Array,
		hostToken?: number,
	) => void;
	onClosed?: (conn: number, code: number, detail: string) => void;
	onSessionDraining?: (conn: number, sessionId: bigint) => void;
	onSessionClosed?: (
		conn: number,
		sessionId: bigint,
		code: number,
		reason: string,
		detail: string,
	) => void;
	onStreamOpened?: (
		conn: number,
		sessionId: bigint,
		stream: number,
		bidi: boolean,
	) => void;
	onStreamData?: (
		conn: number,
		stream: number,
		data: Uint8Array,
		fin: boolean,
		hostToken?: number,
	) => void;
	onStreamReset?: (conn: number, stream: number, code: number) => void;
	/** Peer STOP_SENDING on our send half; the recv half is unaffected. */
	onStreamStopped?: (conn: number, stream: number, code: number) => void;
	/** The peer acknowledged every byte and the FIN of our send half. */
	onStreamFinished?: (conn: number, stream: number) => void;
}

export interface WasmEndpointConstructorOptions {
	limits: {
		maxSessions: number;
		maxHandshakesInFlight: number;
		maxStreamsPerSessionBidi: number;
		maxStreamsPerSessionUni: number;
		maxStreamsGlobal: number;
		maxDatagramSize: number;
		maxQueuedBytesGlobal: number;
		maxQueuedBytesPerSession: number;
		maxQueuedBytesPerStream: number;
		backpressureTimeoutMs: number;
		handshakeTimeoutMs: number;
		idleTimeoutMs: number;
	};
	rateLimits: {
		handshakesPerSec: number;
		handshakesBurst: number;
		streamOpensPerSec: number;
		streamOpensBurst: number;
		datagramsIngressPerSec: number;
		datagramsIngressBurst: number;
	};
	/** Opt-in QUIC TLS 1.3 early data (0-RTT). Default false. */
	enable0Rtt?: boolean;
	/** Opt-in process-shared 0-RTT ticket store. Default false. */
	shareProcess0RttTicketStore?: boolean;
	/** Optional SETTINGS_WT_MAX_SESSIONS (forwarded to the Rust bridge). */
	wtMaxSessions?: number;
	qpackMaxTableCapacity?: number;
	qpackBlockedStreams?: number;
	enableDynamicQpack?: boolean;
}

export function isConstructorOptions(
	value: WasmEndpointConstructorOptions | WasmSessionEvents,
): value is WasmEndpointConstructorOptions {
	return "limits" in value && "rateLimits" in value;
}
