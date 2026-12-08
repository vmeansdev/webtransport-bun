import { WasmEndpointBase } from "./wasm/endpoint-base.js";
import {
	createClientWithFactory,
	createEndpointWithFactory,
} from "./wasm/endpoint-factory.js";
import {
	type ConnStatsSnapshot,
	readConnPeer,
	readConnStats,
	readEndpointTlsSnapshot,
	updateEndpointTls,
} from "./wasm/endpoint-helpers.js";
import {
	formatAddr,
	MemoryTicketStoreHost,
	type TicketStoreHost,
	type WasmClientTrust,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
	wasmTlsRefusalCode,
} from "./wasm/endpoint-types.js";
import { type DecodedWasmEvent, decodeWasmEvent } from "./wasm/event-decode.js";
import { dispatchDecodedWasmEvent } from "./wasm/event-dispatch.js";
import type { UdpTransport } from "./wasm-relay.js";

export {
	type DecodedWasmEvent,
	decodeWasmEvent,
	dispatchDecodedWasmEvent,
	formatAddr,
	MemoryTicketStoreHost,
	type TicketStoreHost,
	type WasmClientTrust,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
	wasmTlsRefusalCode,
};

export class WasmEndpoint extends WasmEndpointBase {
	static create(
		wasm: WasmModule,
		udp: UdpTransport,
		isServer: boolean,
		addr: string,
		peerAddr: string,
		optionsOrEvents: WasmEndpointConstructorOptions | WasmSessionEvents = {},
		events: WasmSessionEvents = {},
	): WasmEndpoint {
		return createEndpointWithFactory(
			(w, u, eid, ev) => new WasmEndpoint(w, u, eid, ev),
			wasm,
			udp,
			isServer,
			addr,
			peerAddr,
			optionsOrEvents,
			events,
		);
	}

	static createPinnedClient(
		wasm: WasmModule,
		udp: UdpTransport,
		addr: string,
		peerAddr: string,
		certHashesBase64: string,
		optionsOrEvents: WasmEndpointConstructorOptions | WasmSessionEvents = {},
		events: WasmSessionEvents = {},
	): WasmEndpoint {
		return createClientWithFactory(
			(w, u, eid, ev) => new WasmEndpoint(w, u, eid, ev),
			wasm,
			udp,
			addr,
			peerAddr,
			{ certHashesBase64 },
			optionsOrEvents,
			events,
		);
	}

	static createCaVerifiedClient(
		wasm: WasmModule,
		udp: UdpTransport,
		addr: string,
		peerAddr: string,
		caPem: string,
		optionsOrEvents: WasmEndpointConstructorOptions | WasmSessionEvents = {},
		events: WasmSessionEvents = {},
	): WasmEndpoint {
		return createClientWithFactory(
			(w, u, eid, ev) => new WasmEndpoint(w, u, eid, ev),
			wasm,
			udp,
			addr,
			peerAddr,
			{ caPem },
			optionsOrEvents,
			events,
		);
	}

	/** Wrap an endpoint already created wasm-side (e.g. via wt_new_server). */
	static adopt(
		wasm: WasmModule,
		udp: UdpTransport,
		eid: number,
		events: WasmSessionEvents = {},
	): WasmEndpoint {
		return new WasmEndpoint(wasm, udp, eid, events);
	}

	// Every operation calls a wt_* function on this.eid. After close() has freed
	// the wasm-side endpoint (wt_close_endpoint), that eid is invalid and may be
	// reused by a later endpoint, so any call here would be a use-after-free (or
	// cross-endpoint injection). Guard each with `closed` — a parked writer whose
	// promise is released during close() can otherwise loop back into
	// streamWrite() as a microtask after the eid is freed.
	connect(authority: string): number {
		if (this.closed) return 0;
		const conn = this.wasm.wt_connect(this.eid, authority);
		this.pump();
		return conn;
	}

	sendDatagram(conn: number, sessionId: bigint, data: Uint8Array): boolean {
		this.datagramSendError = "";
		if (this.closed) {
			this.datagramSendError = "E_SESSION_CLOSED: endpoint is closed";
			return false;
		}
		const ok = this.wasm.wt_send_datagram(this.eid, conn, sessionId, data);
		// Capture the operation-scoped diagnostic before pump() dispatches any
		// unrelated close callback that might consume the endpoint's last error.
		// Always drain the slot: a refused or dropped datagram can leave text
		// behind even when the call reports success, and nothing else clears it.
		const error = this.wasm.wt_take_last_error(this.eid);
		if (!ok) this.datagramSendError = error;
		this.pump();
		return ok;
	}

	maxDatagramSize(conn: number, sessionId: bigint): number {
		if (this.closed) return -1;
		return this.wasm.wt_max_datagram_size(this.eid, conn, sessionId);
	}

	takeDatagramSendError(): string {
		const error = this.datagramSendError;
		this.datagramSendError = "";
		return error;
	}

	/** Open a WebTransport stream; returns its handle or -1. */
	openStream(conn: number, sessionId: bigint, bidi: boolean): number {
		if (this.closed) return -1;
		const s = this.wasm.wt_open_stream(this.eid, conn, sessionId, bidi);
		this.pump();
		return s;
	}

	openSession(conn: number): bigint | null {
		if (this.closed) return null;
		const sid = this.wasm.wt_open_session(this.eid, conn);
		this.pump();
		if (sid < 0) return null;
		return BigInt(sid);
	}

	closeSession(
		conn: number,
		sessionId: bigint,
		code: number,
		reason: string,
	): boolean {
		if (this.closed) return false;
		const ok = this.wasm.wt_close_session(
			this.eid,
			conn,
			sessionId,
			code,
			reason,
		);
		this.pump();
		return ok;
	}

	drainSession(conn: number, sessionId: bigint): boolean {
		if (this.closed) return false;
		// Older wasm builds predate the drain capsule; treating it as a no-op
		// keeps a mismatched module from throwing on a purely advisory signal.
		if (typeof this.wasm.wt_drain_session !== "function") return false;
		const ok = this.wasm.wt_drain_session(this.eid, conn, sessionId);
		this.pump();
		return ok;
	}

	has0Rtt(conn: number): boolean {
		if (this.closed) return false;
		return this.wasm.wt_conn_has_0rtt(this.eid, conn);
	}

	connPeer(conn: number): { ip: string; port: number } | null {
		return this.closed ? null : readConnPeer(this.wasm, this.eid, conn);
	}

	connStats(conn: number): ConnStatsSnapshot | null {
		return this.closed ? null : readConnStats(this.wasm, this.eid, conn);
	}

	updateTls(configJson: string): string {
		return updateEndpointTls(this.wasm, this.eid, this.closed, configJson);
	}

	tlsSnapshot(): string {
		return readEndpointTlsSnapshot(this.wasm, this.eid, this.closed);
	}

	accepted0Rtt(conn: number): boolean {
		if (this.closed) return false;
		return this.wasm.wt_conn_accepted_0rtt(this.eid, conn);
	}

	enable0Rtt(): boolean {
		if (this.closed) return false;
		return this.wasm.wt_enable_0rtt(this.eid);
	}

	/** Drain client tickets for `serverName` into an opaque vault blob. */
	dumpClientTicket(serverName: string): Uint8Array | null {
		if (this.closed) return null;
		const blob = this.wasm.wt_dump_client_ticket(this.eid, serverName);
		return blob.length > 0 ? blob : null;
	}

	/** Hydrate opaque client-ticket blob before connect. */
	importClientTicket(serverName: string, blob: Uint8Array): boolean {
		if (this.closed) return false;
		return this.wasm.wt_import_client_ticket(this.eid, serverName, blob);
	}

	streamWrite(stream: number, data: Uint8Array): number {
		// -1 (not 0) so a parked writeAll loop throws "stream write failed"
		// and terminates instead of busy-looping on zero progress.
		this.streamWriteError = "";
		if (this.closed) {
			this.streamWriteError = "E_SESSION_CLOSED: endpoint is closed";
			return -1;
		}
		const n = this.wasm.wt_stream_write(this.eid, stream, data);
		// A blocked write (0) sets the slot too; drain it so it cannot leak.
		const error = this.wasm.wt_take_last_error(this.eid);
		if (n < 0) this.streamWriteError = error;
		this.pump();
		return n;
	}

	takeStreamWriteError(): string {
		const error = this.streamWriteError;
		this.streamWriteError = "";
		return error;
	}

	/** Pause reading a stream — QUIC flow control throttles the sender. */
	streamPause(stream: number): void {
		if (this.closed) return;
		this.wasm.wt_stream_pause(this.eid, stream);
	}

	/** Resume a paused stream; pump so buffered data and window updates flow. */
	streamResume(stream: number): void {
		if (this.closed) return;
		this.wasm.wt_stream_resume(this.eid, stream);
		this.pump();
	}

	streamFinish(stream: number): void {
		if (this.closed) return;
		this.wasm.wt_stream_finish(this.eid, stream);
		this.pump();
	}

	streamReset(stream: number, code: number): void {
		if (this.closed) return;
		this.wasm.wt_stream_reset(this.eid, stream, code);
		this.pump();
	}

	/** STOP_SENDING on the recv half (cancel an incoming readable). */
	streamStop(stream: number, code: number): void {
		if (this.closed) return;
		this.wasm.wt_stream_stop(this.eid, stream, code);
		this.pump();
	}
}
