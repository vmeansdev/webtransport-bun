import type { UdpTransport } from "../transport/wasm-relay.js";
import {
	parseDest,
	TEXT_DECODER,
	type WasmModule,
	type WasmSessionEvents,
} from "./endpoint-types.js";
import { decodeWasmEvent } from "./event-decode.js";
import { dispatchDecodedWasmEvent } from "./event-dispatch.js";

export type ConnStatsSnapshot = {
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
	datagrams: { droppedIncoming: number };
	smoothedRttMs?: number;
	error?: string;
};

export function readConnPeer(
	wasm: WasmModule,
	eid: number,
	conn: number,
): { ip: string; port: number } | null {
	if (typeof wasm.wt_conn_peer !== "function") return null;
	try {
		const parsed = JSON.parse(wasm.wt_conn_peer(eid, conn)) as {
			ip?: string;
			port?: number;
			error?: string;
		};
		if (typeof parsed.ip !== "string" || typeof parsed.port !== "number") {
			return null;
		}
		return { ip: parsed.ip, port: parsed.port };
	} catch {
		return null;
	}
}

export function readConnStats(
	wasm: WasmModule,
	eid: number,
	conn: number,
	sessionId: bigint,
): ConnStatsSnapshot | null {
	if (typeof wasm.wt_conn_stats !== "function") return null;
	try {
		return JSON.parse(
			wasm.wt_conn_stats(eid, conn, sessionId),
		) as ConnStatsSnapshot;
	} catch {
		return null;
	}
}

export function flushEndpointTransmits(
	wasm: WasmModule,
	eid: number,
	udp: UdpTransport,
): void {
	const out = wasm.wt_poll_transmits(eid);
	let off = 0;
	// Records: [dest_len:u8][dest utf8][pkt_len:u32-le][pkt].
	while (off < out.length) {
		const destLen = out[off] ?? 0;
		off += 1;
		const dest = TEXT_DECODER.decode(out.subarray(off, off + destLen));
		off += destLen;
		if (off + 4 > out.length) break;
		const len =
			(out[off] ?? 0) |
			((out[off + 1] ?? 0) << 8) |
			((out[off + 2] ?? 0) << 16) |
			((out[off + 3] ?? 0) << 24);
		off += 4;
		udp.send(out.subarray(off, off + len), parseDest(dest));
		off += len;
	}
}

/**
 * Send what the engine queued, then dispatch its events. `stopped` ends the
 * event loop once a callback has freed the endpoint.
 */
export function drainEndpointTransmitsAndEvents(
	wasm: WasmModule,
	eid: number,
	udp: UdpTransport,
	events: WasmSessionEvents,
	releaseReservation: (token: number) => boolean,
	onError: ((err: unknown) => void) | null,
	stopped: () => boolean,
): void {
	flushEndpointTransmits(wasm, eid, udp);
	while (!stopped()) {
		const ev = wasm.wt_poll_event(eid);
		if (!ev) break;
		// A throwing user callback must not abort the drain loop (skipping
		// later events, e.g. Closed) or unwind into the UDP data handler.
		try {
			dispatchDecodedWasmEvent(decodeWasmEvent(ev), events, releaseReservation);
		} catch (err) {
			onError?.(err);
		}
	}
}

export function updateEndpointTls(
	wasm: WasmModule,
	eid: number,
	closed: boolean,
	configJson: string,
): string {
	if (closed) {
		return JSON.stringify({ error: "E_SESSION_CLOSED: endpoint is closed" });
	}
	const fn = wasm.wt_update_tls;
	if (typeof fn !== "function") {
		return JSON.stringify({
			error:
				"E_UNSUPPORTED_ARGUMENT: live TLS resolver unavailable on this endpoint",
		});
	}
	return fn.call(wasm, eid, configJson);
}

export function readEndpointTlsSnapshot(
	wasm: WasmModule,
	eid: number,
	closed: boolean,
): string {
	if (closed) {
		return JSON.stringify({
			unknownSniPolicy: "reject",
			defaultCertPresent: false,
			sniServerNames: [],
		});
	}
	const fn = wasm.wt_tls_snapshot;
	if (typeof fn !== "function") {
		return JSON.stringify({
			unknownSniPolicy: "reject",
			defaultCertPresent: true,
			sniServerNames: [],
		});
	}
	return fn.call(wasm, eid);
}
