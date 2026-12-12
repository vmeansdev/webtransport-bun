import {
	createClientWithFactory,
	createEndpointWithFactory,
} from "./endpoint-factory.js";
import type { ConnStatsSnapshot } from "./endpoint-helpers.js";
import { EndpointOps } from "./endpoint-ops.js";
import { EndpointPump } from "./endpoint-pump.js";
import type {
	WasmEndpointConstructorOptions,
	WasmModule,
	WasmSessionEvents,
} from "./endpoint-types.js";
import type { UdpTransport } from "../transport/wasm-relay.js";

export {
	formatAddr,
	MemoryTicketStoreHost,
	type TicketStoreHost,
	type WasmClientTrust,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
	wasmTlsRefusalCode,
} from "./endpoint-types.js";
export {
	type DecodedWasmEvent,
	decodeWasmEvent,
} from "./event-decode.js";
export { dispatchDecodedWasmEvent } from "./event-dispatch.js";

export class WasmEndpoint {
	private readonly pumper: EndpointPump;
	private readonly ops: EndpointOps;
	/** Reports an exception thrown by a user event callback during dispatch. */
	onError: ((err: unknown) => void) | null = null;

	private constructor(
		wasm: WasmModule,
		udp: UdpTransport,
		eid: number,
		events: WasmSessionEvents = {},
	) {
		this.pumper = new EndpointPump(wasm, udp, eid, events, () => this.onError);
		this.ops = new EndpointOps(wasm, eid, this.pumper);
	}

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
			WasmEndpoint.adopt,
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
			WasmEndpoint.adopt,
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
			WasmEndpoint.adopt,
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

	releaseHostReservation(token: number): boolean {
		return this.pumper.releaseHostReservation(token);
	}

	takeLastError(): string {
		return this.ops.takeLastError();
	}

	governorSnapshot(): string {
		return this.ops.governorSnapshot();
	}

	waitForProgress(maxMs?: number, since?: number): Promise<void> {
		return this.pumper.waitForProgress(maxMs, since);
	}

	pump(): void {
		this.pumper.pump();
	}

	/** Close ONE connection (CONNECTION_CLOSE to the peer); others unaffected. */
	closeConn(conn: number, code = 0, reason = ""): void {
		this.ops.closeConn(conn, code, reason);
	}

	/** @internal Hold reservation releases until {@link beginClose}; see the pump's. */
	holdReleases(): void {
		this.pumper.holdReleases();
	}

	/** Begin deterministic teardown while reservation-release calls remain valid. */
	beginClose(): void {
		this.pumper.beginClose();
	}

	/** Finish teardown after the manager has released every retained payload. */
	finishClose(): void {
		this.pumper.beginClose();
		this.ops.captureClosedSnapshots();
		this.pumper.finishClose();
	}

	close(): void {
		this.beginClose();
		this.finishClose();
	}

	connect(authority: string): number {
		const conn = this._allocateConnection(authority);
		this.pump();
		return conn;
	}

	/** @internal The manager registers its pending session before pumping. */
	_allocateConnection(authority: string): number {
		return this.ops.allocateConnection(authority);
	}

	sendDatagram(conn: number, sessionId: bigint, data: Uint8Array): boolean {
		return this.ops.sendDatagram(conn, sessionId, data);
	}

	maxDatagramSize(conn: number, sessionId: bigint): number {
		return this.ops.maxDatagramSize(conn, sessionId);
	}

	takeDatagramSendError(): string {
		return this.ops.takeDatagramSendError();
	}

	/**
	 * Open a WebTransport stream; returns its handle or -1. `retry` marks an
	 * open waiting for a slot whose refusal was already counted.
	 */
	openStream(
		conn: number,
		sessionId: bigint,
		bidi: boolean,
		retry = false,
	): number {
		return this.ops.openStream(conn, sessionId, bidi, retry);
	}

	openSession(conn: number): bigint | null {
		const sid = this._allocateSession(conn);
		this.pump();
		return sid;
	}

	/** @internal The manager registers this CONNECT stream before pumping. */
	_allocateSession(conn: number): bigint | null {
		return this.ops.allocateSession(conn);
	}

	closeSession(
		conn: number,
		sessionId: bigint,
		code: number,
		reason: string,
	): boolean {
		return this.ops.closeSession(conn, sessionId, code, reason);
	}

	drainSession(conn: number, sessionId: bigint): boolean {
		return this.ops.drainSession(conn, sessionId);
	}

	has0Rtt(conn: number): boolean {
		return this.ops.has0Rtt(conn);
	}

	connPeer(conn: number): { ip: string; port: number } | null {
		return this.ops.connPeer(conn);
	}

	/** Connection counters, with the endpoint's datagram drops for `sessionId`. */
	connStats(conn: number, sessionId: bigint): ConnStatsSnapshot | null {
		return this.ops.connStats(conn, sessionId);
	}

	updateTls(configJson: string): string {
		return this.ops.updateTls(configJson);
	}

	tlsSnapshot(): string {
		return this.ops.tlsSnapshot();
	}

	accepted0Rtt(conn: number): boolean {
		return this.ops.accepted0Rtt(conn);
	}

	handshakeConfirmed(conn: number): boolean {
		return this.ops.handshakeConfirmed(conn);
	}

	enable0Rtt(): boolean {
		return this.ops.enable0Rtt();
	}

	/** Drain client tickets for `serverName` into an opaque vault blob. */
	dumpClientTicket(serverName: string): Uint8Array | null {
		return this.ops.dumpClientTicket(serverName);
	}

	/** Hydrate opaque client-ticket blob before connect. */
	importClientTicket(serverName: string, blob: Uint8Array): boolean {
		return this.ops.importClientTicket(serverName, blob);
	}

	streamWrite(stream: number, data: Uint8Array): number {
		return this.ops.streamWrite(stream, data);
	}

	takeStreamWriteError(): string {
		return this.ops.takeStreamWriteError();
	}

	/** Pause reading a stream — QUIC flow control throttles the sender. */
	streamPause(stream: number): void {
		this.ops.streamPause(stream);
	}

	/** Resume a paused stream; pump so buffered data and window updates flow. */
	streamResume(stream: number): void {
		this.ops.streamResume(stream);
	}

	streamFinish(stream: number): void {
		this.ops.streamFinish(stream);
	}

	streamReset(stream: number, code: number): void {
		this.ops.streamReset(stream, code);
	}

	/** STOP_SENDING on the recv half (cancel an incoming readable). */
	streamStop(stream: number, code: number): void {
		this.ops.streamStop(stream, code);
	}
}
