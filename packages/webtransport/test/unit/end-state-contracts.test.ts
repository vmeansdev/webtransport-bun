import { expect, test } from "bun:test";
import { Readable } from "node:stream";
import {
	isSessionCloseError,
	toWebTransportError,
} from "../../src/native/error-helpers.js";
import { SessionEndDrain } from "../../src/native/streams/session-end-drain.js";
import { SessionStreams } from "../../src/native/streams/session-streams.js";
import {
	WT_ENDED_WITH_SESSION,
	WT_SESSION_END,
} from "../../src/native/streams/stream-common.js";
import { WebTransportError } from "../../src/shared/errors.js";
import { StreamActivity } from "../../src/shared/stream-idle.js";
import {
	readConnPeer,
	readConnStats,
} from "../../src/wasm/endpoint/endpoint-helpers.js";
import { EndpointOps } from "../../src/wasm/endpoint/endpoint-ops.js";
import { withTimeout } from "../helpers/harness.js";

test("only the latest read can end drain eligibility and a send failure waits for EOF", async () => {
	const state = new SessionEndDrain();
	expect(state.pending).toBeUndefined();
	const prior = Promise.withResolvers<"done">(),
		current = Promise.withResolvers<"data">();
	state.trackNodeRead(prior.promise);
	state.trackNodeRead(current.promise);
	prior.resolve("done");
	await Promise.resolve();
	const events: unknown[] = [];
	const done = state.drainNode(async () => {
		events.push("EOF");
		return "done";
	});
	if (!done) throw Error("superseded read cleared the live read");
	expect(state.pending).toBe(done);
	const error = Error("send failed");
	state.after((err) => events.push(err))(error);
	expect(events).toEqual([]);
	current.resolve("data");
	await withTimeout(done, 1000, "drain EOF");
	expect(events).toEqual(["EOF", error]);
	expect(state.pending).toBeUndefined();
	expect(state.drainNode(async () => "done")).toBeUndefined();
});

for (const first of ["connection", "reader"])
	test(`session release waits for both parties when ${first} finishes first`, async () => {
		const disposed = Promise.withResolvers<void>();
		const conn = Promise.withResolvers<void>(),
			read = Promise.withResolvers<void>();
		const events: string[] = [];
		const registry = new SessionStreams({
			add() {
				events.push("add");
			},
			delete() {
				events.push("delete");
			},
		});
		const stream = Object.assign(new Readable({ read() {} }), {
			[WT_SESSION_END]() {
				events.push("end");
				return read.promise;
			},
			[WT_ENDED_WITH_SESSION]() {
				return true;
			},
		});
		new StreamActivity(stream);
		const handle = {
			dispose() {
				events.push("dispose");
				disposed.resolve();
			},
		};
		registry.track(stream, handle);
		expect(registry.trackedHandleCount).toBe(1);
		registry.end(conn.promise);
		registry.end(conn.promise);
		expect(registry.trackedHandleCount).toBe(0);
		stream.emit("close");
		const [a, b] = first === "connection" ? [conn, read] : [read, conn];
		a.resolve();
		await new Promise<void>((resolve) => setTimeout(resolve, 0));
		expect(events).toEqual(["add", "end", "delete"]);
		b.resolve();
		await withTimeout(disposed.promise, 1000, "native handle disposal");
		expect(events).toEqual(["add", "end", "delete", "dispose"]);
		expect(registry.trackedHandleCount).toBe(0);
	});

test("a stream closed independently leaves the registry before session shutdown", () => {
	const registry = new SessionStreams();
	const stream = Object.assign(new Readable({ read() {} }), {
		[WT_SESSION_END]() {
			throw Error("already closed");
		},
		[WT_ENDED_WITH_SESSION]() {
			return false;
		},
	});
	const handle = {
		dispose() {
			throw Error("already disposed");
		},
	};
	registry.track(stream, handle);
	stream.emit("close");
	expect(registry.trackedHandleCount).toBe(0);
	registry.end();
});

test("explicit known codes override wrapper text and retain stream metadata", () => {
	const failure = Object.assign(Error("E_INTERNAL: rejected"), {
		code: "E_QUEUE_FULL",
	});
	expect(toWebTransportError(failure)).toMatchObject({
		code: "E_QUEUE_FULL",
		message: "E_INTERNAL: rejected",
	});
	expect(toWebTransportError({ code: "NOT_A_CODE" }).code).toBe("E_INTERNAL");
	const reset = new WebTransportError("E_STREAM_RESET", "reset", {
		streamErrorCode: 22,
	});
	expect(toWebTransportError(reset)).toMatchObject({
		streamErrorCode: 22,
		code: "E_STREAM_RESET",
	});
	expect(isSessionCloseError(Error("connection closed by peer"))).toBe(true);
	expect(isSessionCloseError("connection locally closed")).toBe(true);
	expect(isSessionCloseError(Error("E_STREAM_RESET"))).toBe(false);
});

test("endpoint retains totals but zeroes live gauges and never calls a freed engine", () => {
	const pump = {
		closed: false,
		pump() {
			throw Error("unexpected work");
		},
	};
	const calls: string[] = [];
	const wasm = {
		wt_governor_snapshot() {
			calls.push("governor");
			return '{"sessionsActive":2,"queuedBytesGlobal":5,"accepted":9}';
		},
		wt_tls_snapshot() {
			calls.push("tls");
			return '{"defaultCertPresent":true}';
		},
		wt_dump_client_ticket(_: number, name: string) {
			calls.push(name);
			return name === "a" ? Uint8Array.of(3) : new Uint8Array();
		},
	};
	const ops = new EndpointOps(wasm as never, 2, pump as never);
	expect(ops.dumpClientTicket("a")).toEqual(Uint8Array.of(3));
	expect(ops.dumpClientTicket("b")).toBeNull();
	ops.captureClosedSnapshots();
	ops.captureClosedSnapshots();
	pump.closed = true;
	ops.closeConn(4);
	expect(ops.closeSession(4, 1n, 0, "")).toBe(false);
	expect(ops.dumpClientTicket("a")).toBeNull();
	expect(ops.takeLastError()).toBe("");
	expect(ops.sendDatagram(4, 1n, Uint8Array.of(1))).toBe(false);
	expect(ops.takeDatagramSendError()).toBe(
		"E_SESSION_CLOSED: endpoint is closed",
	);
	expect(ops.takeDatagramSendError()).toBe("");
	expect(ops.streamWrite(4, Uint8Array.of(1))).toBe(-1);
	expect(ops.takeStreamWriteError()).toBe(
		"E_SESSION_CLOSED: endpoint is closed",
	);
	expect(ops.takeStreamWriteError()).toBe("");
	expect(JSON.parse(ops.governorSnapshot())).toEqual({
		sessionsActive: 0,
		queuedBytesGlobal: 0,
		accepted: 9,
	});
	expect(JSON.parse(ops.tlsSnapshot())).toEqual({ defaultCertPresent: true });
	expect(calls).toEqual(["a", "b", "governor", "tls"]);
});
test("peer and stats bridge forwards endpoint, connection and session identifiers", () => {
	const wasm = {
		wt_conn_peer: (e: number, c: number) =>
			JSON.stringify({ ip: "::1", port: e * 100 + c }),
		wt_conn_stats: (e: number, c: number, s: bigint) =>
			JSON.stringify({
				bytesSent: e,
				bytesReceived: c,
				packetsSent: Number(s),
			}),
	};
	expect(readConnPeer(wasm as never, 2, 7)).toEqual({ ip: "::1", port: 207 });
	expect(readConnStats(wasm as never, 2, 7, 9n)).toMatchObject({
		bytesSent: 2,
		bytesReceived: 7,
		packetsSent: 9,
	});
	expect(readConnPeer({} as never, 2, 7)).toBeNull();
	expect(readConnStats({} as never, 2, 7, 9n)).toBeNull();
});

test("endpoint handshake and pause stop at closure and only failed writes retain errors", () => {
	const calls: unknown[] = [];
	const pump = {
		closed: false,
		pump: (progress: boolean) => calls.push(progress),
	};
	const outcomes = [0, 1, -1];
	const ops = new EndpointOps(
		{
			wt_conn_accepted_0rtt: (...args: number[]) => {
				calls.push(args);
				return true;
			},
			wt_conn_handshake_confirmed: (...args: number[]) => {
				calls.push(args);
				return false;
			},
			wt_stream_pause: (...args: number[]) => calls.push(args),
			wt_stream_write: () => outcomes.shift(),
			wt_take_last_error: () =>
				outcomes.length ? "blocked" : "E_STREAM_RESET",
		} as never,
		2,
		pump as never,
	);
	expect(ops.accepted0Rtt(3)).toBe(true);
	expect(ops.handshakeConfirmed(4)).toBe(false);
	ops.streamPause(5);
	for (const n of [0, 1, -1]) {
		expect(ops.streamWrite(7, Uint8Array.of(1))).toBe(n);
		expect(ops.takeStreamWriteError()).toBe(n < 0 ? "E_STREAM_RESET" : "");
		expect(ops.takeStreamWriteError()).toBe("");
	}
	pump.closed = true;
	expect(ops.accepted0Rtt(3)).toBe(false);
	expect(ops.handshakeConfirmed(4)).toBe(true);
	ops.streamPause(5);
	expect(calls).toEqual([[2, 3], [2, 4], [2, 5], false, true, true]);
});
