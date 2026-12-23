import { expect, spyOn, test } from "bun:test";
import { Readable } from "node:stream";
import {
	isSessionCloseError,
	toWebTransportError,
} from "../../src/native/error-helpers.js";
import { SessionIdleStreams } from "../../src/native/session/session-idle.js";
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
import { createDatagramReadable } from "../../src/wasm/facade/wt-datagrams.js";
import { serveOverUdp } from "../../src/wasm/server/server.js";
import { createServer } from "../../src/wasm/server/wasm-create-server.js";
import { childResult, runChild } from "../helpers/child.js";
import { withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";
import { fakeModuleWithHostTokens } from "../helpers/wasm-limits-setup.js";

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
	for (const code of ["E_SESSION_CLOSED", "E_SESSION_IDLE_TIMEOUT"])
		expect(isSessionCloseError(nativeFailure(code))).toBe(true);
	expect(isSessionCloseError(nativeFailure("E_STREAM_RESET"))).toBe(false);
	expect(isSessionCloseError(Error("E_SESSION_CLOSED")), "text").toBe(false);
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
	const ops = new EndpointOps(
		{
			...wasm,
			wt_conn_stats() {
				calls.push("stats");
				return '{"bytesSent":7}';
			},
		} as never,
		2,
		pump as never,
	);
	expect(ops.dumpClientTicket("a")).toEqual(Uint8Array.of(3));
	expect(ops.dumpClientTicket("b")).toBeNull();
	ops.captureClosedSnapshots();
	ops.captureClosedSnapshots();
	pump.closed = true;
	expect(ops.connStats(4, 1n)).toBeNull();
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

test("late datagrams already dispatched at facade cancellation release their reservation once", async () => {
	type Arrival = (data: Uint8Array, reservation?: { release(): void }) => void;
	const listeners: Arrival[] = [];
	const retains: boolean[] = [];
	const events: string[] = [];
	const { readable } = createDatagramReadable(
		{
			maxQueuedBytesPerSession: 1,
			onDatagram(handler: Arrival, options?: { retainReservation?: boolean }) {
				retains.push(options?.retainReservation === true);
				listeners.push(handler);
			},
			recordDatagramDropped() {
				events.push("drop");
			},
		} as never,
		"default",
	);
	const late = listeners[0];
	if (!late) throw Error("facade did not subscribe");
	await withTimeout(readable.cancel(), 1000, "facade cancel");
	expect(retains).toEqual([true, false]);
	const discard = listeners[1];
	if (!discard) throw Error("missing post-cancel handler");
	expect(discard).not.toBe(late);
	discard(Uint8Array.of(3));
	expect(events).toEqual(["drop"]);
	events.length = 0;
	// Two arrivals overflow a one-byte queue if the terminated callback falls through.
	for (const byte of [1, 2])
		late(Uint8Array.of(byte), {
			release() {
				events.push("release");
			},
		});
	expect(events).toEqual(["release", "drop", "release", "drop"]);
});

test("idle sampling removes a collected owner before its finalizer runs", () => {
	const watch = new SessionIdleStreams(
		{
			id: "a",
			peerIp: "::1",
			peerPort: 42,
			metricsSnapshot: () => ({ streamsActive: 1 }),
		},
		{ debug: false, thresholdMs: 1, streamCap: 1 },
	);
	const activity = new StreamActivity();
	const owner = {};
	watch.add(activity, owner);
	activity.at = performance.now() - 50;
	expect(watch.count()).toBe(1);
	// Simulate collection for a single synchronous dereference only.
	const ref = spyOn(WeakRef.prototype, "deref").mockReturnValueOnce(undefined);
	try {
		const afterCollection = watch.count();
		ref.mockRestore();
		expect(afterCollection).toBe(0);
		expect(watch.count()).toBe(0);
	} finally {
		ref.mockRestore();
		watch.end();
	}
});

test("implicit Direct Sockets bind preserves the last pin and rejects a missing live pin", async () => {
	const host = globalThis as { UDPSocket?: unknown };
	const prior = Object.getOwnPropertyDescriptor(host, "UDPSocket");
	const binds: unknown[] = [];
	let closes = 0;
	host.UDPSocket = class {
		constructor(opts: unknown) {
			binds.push(opts);
		}
		opened = Promise.resolve({
			readable: new ReadableStream(),
			writable: new WritableStream(),
			localPort: 4433,
		});
		async close() {
			closes++;
		}
	};
	const wasm = fakeModuleWithHostTokens(new Set());
	wasm.wt_new_server_with_options = () =>
		JSON.stringify({ eid: 81, hashBase64: "cGlu" });
	let hasPin = true;
	wasm.wt_tls_snapshot = () =>
		JSON.stringify({
			defaultCertPresent: hasPin,
			defaultCertHashBase64: hasPin ? "cGlu" : undefined,
			unknownSniPolicy: "reject",
			sniServerNames: [],
		});
	try {
		const server = await withTimeout(
			createServer({
				wasm,
				port: 4433,
				host: "127.0.0.2",
				tls: { allowSelfSigned: true },
				onSession() {},
			}),
			2000,
			"implicit bind",
		);
		try {
			expect(binds).toEqual([{ localAddress: "127.0.0.2", localPort: 4433 }]);
			expect(server.certHashBase64).toBe("cGlu");
			hasPin = false;
			expect(() => server.certHashBase64).toThrow(
				expect.objectContaining({
					code: "E_TLS",
					message: expect.stringMatching(/cert.*hash/i),
				}),
			);
			hasPin = true;
		} finally {
			await withTimeout(server.close(), 2000, "implicit shutdown");
		}
		expect(closes).toBe(1);
		hasPin = false;
		expect(server.certHashBase64).toBe("cGlu");
	} finally {
		if (prior) Object.defineProperty(host, "UDPSocket", prior);
		else delete host.UDPSocket;
	}
});

test("a missing startup hash fails TLS and releases the adopted endpoint and socket", async () => {
	const wasm = fakeModuleWithHostTokens(new Set());
	const freed: number[] = [];
	let closes = 0;
	wasm.wt_new_server_with_options = () =>
		JSON.stringify({ eid: 82, hashBase64: "" });
	wasm.wt_tls_snapshot = () =>
		JSON.stringify({
			defaultCertPresent: false,
			unknownSniPolicy: "reject",
			sniServerNames: [],
		});
	wasm.wt_close_endpoint = (eid) => {
		freed.push(eid);
	};
	await expect(
		withTimeout(
			createServer({
				wasm,
				port: 4433,
				tls: { allowSelfSigned: true },
				onSession() {},
				bind: async () => ({
					send() {},
					onPacket() {},
					async close() {
						closes++;
					},
				}),
			}),
			2000,
			"missing pin",
		),
	).rejects.toMatchObject({
		code: "E_TLS",
		message: expect.stringMatching(/cert.*hash/i),
	});
	expect(freed).toEqual([82]);
	expect(closes).toBe(1);
});

test("pre-adoption endpoint close failure does not mask setup or skip UDP cleanup", async () => {
	const wasm = fakeModuleWithHostTokens(new Set());
	const failure = Error("receive registration failed");
	const order: string[] = [];
	wasm.wt_new_server_with_options = () =>
		JSON.stringify({ eid: 83, hashBase64: "cGlu" });
	wasm.wt_close_endpoint = (eid) => {
		order.push("endpoint " + eid);
		throw Error("cleanup failed");
	};
	await expect(
		withTimeout(
			serveOverUdp(
				wasm,
				async () => ({
					send() {},
					onPacket() {
						throw failure;
					},
					async close() {
						order.push("udp");
					},
				}),
				{ localPort: 4433, onSession() {} },
			),
			2000,
			"pre-adoption error",
		),
	).rejects.toBe(failure);
	expect(order).toEqual(["endpoint 83", "udp"]);
});

test("Windows ticket dispatch uses path reads and an exclusive string flag without POSIX mode", async () => {
	const store = new URL(
		"../../src/wasm/client/ticket-store-hosts.ts",
		import.meta.url,
	).href;
	// Check call shapes even on Unix. The hosted Windows suite owns OS behavior.
	const result = childResult(
		await runChild(
			`
import fs from "node:fs";
import {mock} from "bun:test";
import {join} from "node:path";
const dir=join(import.meta.dir,"tickets");
const real={...fs};
const calls=[];
mock.module("node:fs",()=>({
 ...real,
 openSync(...args){
 if(String(args[0]).startsWith(dir))calls.push(["open",...args.slice(1)]);
 return real.openSync(...args);
 },
 readFileSync(path,...args){
 if(typeof path==="number" || String(path).startsWith(dir))calls.push(["read",typeof path]);
 return real.readFileSync(path,...args);
 }
}));
const {FileTicketStoreHost}=await import(${JSON.stringify(store)});
Object.defineProperty(process,"platform",{value:"win32"});
const host=new FileTicketStoreHost(dir);
await host.put("k",Uint8Array.of(0,255,42));
const data=await host.get("k");
report({calls,data:[...data]});
`,
			{},
			10000,
		),
	);
	expect(result.calls).toEqual([
		["open", "wx"],
		["read", "string"],
	]);
	expect(result.data).toEqual([0, 255, 42]);
});
