import type { ConnStatsSnapshot } from "./endpoint-helpers.js";
import {
	readConnPeer,
	readConnStats,
	readEndpointTlsSnapshot,
	updateEndpointTls,
} from "./endpoint-helpers.js";
import type { EndpointPump } from "./endpoint-pump.js";
import type { WasmModule } from "./endpoint-types.js";

/** Governor fields that describe live state, not a running total. */
const GOVERNOR_GAUGES = [
	"sessionsActive",
	"handshakesInFlight",
	"streamsActiveGlobal",
	"queuedBytesGlobal",
	"hostTokensActive",
	"rateLimitBucketCount",
	"rateLimitPrefixBucketCount",
	"wtSessionsActive",
];

export class EndpointOps {
	datagramSendError = "";
	streamWriteError = "";
	/** The last governor and TLS snapshots, taken just before the eid is freed. */
	private closedGovernor: string | null = null;
	private closedTls: string | null = null;

	constructor(
		public wasm: WasmModule,
		public eid: number,
		private pumper: EndpointPump,
	) {}

	takeLastError(): string {
		if (this.pumper.closed) return "";
		return this.wasm.wt_take_last_error(this.eid);
	}

	governorSnapshot(): string {
		if (this.pumper.closed) return this.closedGovernor ?? "{}";
		return this.wasm.wt_governor_snapshot(this.eid);
	}

	/**
	 * Keep the counters a closed endpoint can no longer be asked for, so a
	 * scrape after close reads the final totals instead of zero. Live gauges
	 * read 0: nothing is in flight once the endpoint is gone.
	 */
	captureClosedSnapshots(): void {
		if (this.pumper.closed || this.closedGovernor !== null) return;
		try {
			const governor = JSON.parse(this.governorSnapshot()) as Record<
				string,
				unknown
			>;
			for (const key of GOVERNOR_GAUGES) {
				if (key in governor) governor[key] = 0;
			}
			this.closedGovernor = JSON.stringify(governor);
		} catch {
			this.closedGovernor = "{}";
		}
		this.closedTls = this.tlsSnapshot();
	}

	closeConn(conn: number, code = 0, reason = ""): void {
		// Guard like every other op: after close() freed the eid, calling
		// wt_close_conn on it is a use-after-free. Reachable via
		// WasmWebTransport.close() → session.close() → mgr.closeSession().
		if (this.pumper.closed) return;
		this.wasm.wt_close_conn(this.eid, conn, code, reason);
		this.pumper.pump();
	}

	// Every operation calls a wt_* function on this.eid. After close() has freed
	// the wasm-side endpoint (wt_close_endpoint), that eid is invalid and may be
	// reused by a later endpoint, so any call here would be a use-after-free (or
	// cross-endpoint injection). Guard each with `closed` — a parked writer whose
	// promise is released during close() can otherwise loop back into
	// streamWrite() as a microtask after the eid is freed.
	connect(authority: string): number {
		if (this.pumper.closed) return 0;
		const conn = this.wasm.wt_connect(this.eid, authority);
		this.pumper.pump();
		return conn;
	}

	sendDatagram(conn: number, sessionId: bigint, data: Uint8Array): boolean {
		this.datagramSendError = "";
		if (this.pumper.closed) {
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
		this.pumper.pump();
		return ok;
	}

	maxDatagramSize(conn: number, sessionId: bigint): number {
		if (this.pumper.closed) return -1;
		return this.wasm.wt_max_datagram_size(this.eid, conn, sessionId);
	}

	takeDatagramSendError(): string {
		const error = this.datagramSendError;
		this.datagramSendError = "";
		return error;
	}

	openStream(
		conn: number,
		sessionId: bigint,
		bidi: boolean,
		retry = false,
	): number {
		if (this.pumper.closed) return -1;
		const s = (
			retry ? this.wasm.wt_retry_open_stream : this.wasm.wt_open_stream
		)(this.eid, conn, sessionId, bidi);
		this.pumper.pump();
		return s;
	}

	openSession(conn: number): bigint | null {
		if (this.pumper.closed) return null;
		const sid = this.wasm.wt_open_session(this.eid, conn);
		this.pumper.pump();
		if (sid < 0) return null;
		return BigInt(sid);
	}

	closeSession(
		conn: number,
		sessionId: bigint,
		code: number,
		reason: string,
	): boolean {
		if (this.pumper.closed) return false;
		const ok = this.wasm.wt_close_session(
			this.eid,
			conn,
			sessionId,
			code,
			reason,
		);
		this.pumper.pump();
		return ok;
	}

	drainSession(conn: number, sessionId: bigint): boolean {
		if (this.pumper.closed) return false;
		// Older wasm builds predate the drain capsule; treating it as a no-op
		// keeps a mismatched module from throwing on a purely advisory signal.
		if (typeof this.wasm.wt_drain_session !== "function") return false;
		const ok = this.wasm.wt_drain_session(this.eid, conn, sessionId);
		this.pumper.pump();
		return ok;
	}

	has0Rtt(conn: number): boolean {
		if (this.pumper.closed) return false;
		return this.wasm.wt_conn_has_0rtt(this.eid, conn);
	}

	connPeer(conn: number): { ip: string; port: number } | null {
		return this.pumper.closed ? null : readConnPeer(this.wasm, this.eid, conn);
	}

	connStats(conn: number, sessionId: bigint): ConnStatsSnapshot | null {
		return this.pumper.closed
			? null
			: readConnStats(this.wasm, this.eid, conn, sessionId);
	}

	updateTls(configJson: string): string {
		return updateEndpointTls(
			this.wasm,
			this.eid,
			this.pumper.closed,
			configJson,
		);
	}

	tlsSnapshot(): string {
		if (this.pumper.closed && this.closedTls !== null) return this.closedTls;
		return readEndpointTlsSnapshot(this.wasm, this.eid, this.pumper.closed);
	}

	accepted0Rtt(conn: number): boolean {
		if (this.pumper.closed) return false;
		return this.wasm.wt_conn_accepted_0rtt(this.eid, conn);
	}

	handshakeConfirmed(conn: number): boolean {
		if (this.pumper.closed) return true;
		return this.wasm.wt_conn_handshake_confirmed?.(this.eid, conn) ?? true;
	}

	enable0Rtt(): boolean {
		if (this.pumper.closed) return false;
		return this.wasm.wt_enable_0rtt(this.eid);
	}

	dumpClientTicket(serverName: string): Uint8Array | null {
		if (this.pumper.closed) return null;
		const blob = this.wasm.wt_dump_client_ticket(this.eid, serverName);
		return blob.length > 0 ? blob : null;
	}

	importClientTicket(serverName: string, blob: Uint8Array): boolean {
		if (this.pumper.closed) return false;
		return this.wasm.wt_import_client_ticket(this.eid, serverName, blob);
	}

	streamWrite(stream: number, data: Uint8Array): number {
		// -1 (not 0) so a parked writeAll loop throws "stream write failed"
		// and terminates instead of busy-looping on zero progress.
		this.streamWriteError = "";
		if (this.pumper.closed) {
			this.streamWriteError = "E_SESSION_CLOSED: endpoint is closed";
			return -1;
		}
		const n = this.wasm.wt_stream_write(this.eid, stream, data);
		// A blocked write (0) sets the slot too; drain it so it cannot leak.
		const error = this.wasm.wt_take_last_error(this.eid);
		if (n < 0) this.streamWriteError = error;
		// A write that wrote nothing is no progress for other parked writers.
		this.pumper.pump(n !== 0);
		return n;
	}

	takeStreamWriteError(): string {
		const error = this.streamWriteError;
		this.streamWriteError = "";
		return error;
	}

	streamPause(stream: number): void {
		if (this.pumper.closed) return;
		this.wasm.wt_stream_pause(this.eid, stream);
	}

	streamResume(stream: number): void {
		if (this.pumper.closed) return;
		this.wasm.wt_stream_resume(this.eid, stream);
		this.pumper.pump();
	}

	streamFinish(stream: number): void {
		if (this.pumper.closed) return;
		this.wasm.wt_stream_finish(this.eid, stream);
		this.pumper.pump();
	}

	streamReset(stream: number, code: number): void {
		if (this.pumper.closed) return;
		this.wasm.wt_stream_reset(this.eid, stream, code);
		this.pumper.pump();
	}

	streamStop(stream: number, code: number): void {
		if (this.pumper.closed) return;
		this.wasm.wt_stream_stop(this.eid, stream, code);
		this.pumper.pump();
	}
}
