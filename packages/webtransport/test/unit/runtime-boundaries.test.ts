import { expect, spyOn, test } from "bun:test";
import {
	buildNativeAddonLoadErrorMessage,
	tryLoadNativeAddon,
} from "../../src/native/addon.js";
import { mapClientTlsOptions } from "../../src/native/client/client-tickets.js";
import type { WebTransportState } from "../../src/native/facade/w3c-datagrams.js";
import {
	buildTransportConnectionStats,
	wireConnectLifecycle,
} from "../../src/native/facade/webtransport-facade-helpers.js";
import {
	createServerDispatchState,
	createServerSessionDispatcher,
} from "../../src/native/server/server-dispatcher.js";
import { SessionIdleStreams } from "../../src/native/session/session-idle.js";
import { openStreamWithWait } from "../../src/native/streams/stream-open.js";
import { createServer } from "../../src/portable.js";
import { StreamActivity } from "../../src/shared/stream-idle.js";
import { nativeFailure } from "../helpers/native-failure.js";
import { drainEndpointTransmitsAndEvents } from "../../src/wasm/endpoint/endpoint-helpers.js";
import { dispatchDecodedWasmEvent } from "../../src/wasm/endpoint/event-dispatch.js";
import { ManagerStreamRegistry } from "../../src/wasm/manager/manager-streams.js";
import * as wasmServer from "../../src/wasm/server/wasm-create-server.js";
import { boundedUdpClose } from "../../src/wasm/transport/udp-close.js";

test("candidate load messages preserve thrown details and count only omitted attempts", () => {
	const { failures } = tryLoadNativeAddon(
		(path) => {
			throw path === "base/a" ? new Error("first") : "second";
		},
		["base"],
		["a", "b"],
	);
	expect(failures).toEqual([
		{ request: "base/a", message: "first" },
		{ request: "base/b", message: "second" },
	]);
	expect(buildNativeAddonLoadErrorMessage(failures, 2)).toBe(
		"Native addon not loaded. Candidate load errors:\n- base/a: first\n- base/b: second",
	);
	expect(
		buildNativeAddonLoadErrorMessage(
			[...failures, { request: "base/c", message: "third" }],
			1,
		),
		"count only omitted attempts",
	).toBe(
		"Native addon not loaded. Candidate load errors:\n- base/a: first\n- ... and 2 more attempt(s)",
	);
	expect(buildNativeAddonLoadErrorMessage(failures, 1)).toBe(
		"Native addon not loaded. Candidate load errors:\n- base/a: first\n- ... and 1 more attempt(s)",
	);
});

test("close while connecting warns with only the late error detail unless suppressed", () => {
	const mod = new URL(
		"../../src/native/facade/webtransport-facade-helpers.ts",
		import.meta.url,
	).href;
	for (const flag of ["0", "1"]) {
		const run = Bun.spawnSync(
			[
				process.execPath,
				"-e",
				`
import {wireConnectLifecycle} from ${JSON.stringify(mod)};
const warnings = [];
console.warn=(message)=>warnings.push(message);
for(const cause of [new Error("late error"),"late string"]){
 const {closed}=wireConnectLifecycle({
   sessionPromise:Promise.reject(cause),getState:()=>"failed",setState:()=>{},setFailConnecting:()=>{},isClosedWhileConnecting:()=>true,
 });
 await closed.catch(()=>{});
}
console.log(JSON.stringify(warnings));
`,
			],
			{
				env: {
					...process.env,
					WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN: flag,
				},
				timeout: 5000,
			},
		);
		expect(run.exitCode, run.stderr.toString()).toBe(0);
		expect(JSON.parse(run.stdout.toString())).toEqual(
			flag === "1"
				? []
				: [
						"[webtransport] connect failed after close() during connect: late error",
						"[webtransport] connect failed after close() during connect: late string",
					],
		);
	}
});

test("dial rejection fails both promises without overwriting failed state", async () => {
	const failure = new Error("dial rejected");
	let state: WebTransportState = "connecting";
	const transitions: WebTransportState[] = [];
	const { ready, closed } = wireConnectLifecycle({
		sessionPromise: Promise.reject(failure),
		getState: () => state,
		setState(next) {
			state = next;
			transitions.push(next);
		},
		setSession() {
			throw Error("rejected dial installed a session");
		},
		getPendingCloseInfo: () => null,
		isClosedWhileConnecting: () => false,
		setFailConnecting() {},
	});
	await expect(ready, "dial ready must reject").rejects.toBe(failure);
	await expect(closed, "dial closed must reject").rejects.toBe(failure);
	expect(transitions).toEqual(["failed"]);
});

test("session settlement closes connected transports without overwriting failed state", async () => {
	for (const failed of [false, true]) {
		let state: WebTransportState = "connecting";
		let fail!: (error: never) => void;
		const transitions: string[] = [];
		const signals = wireConnectLifecycle({
			sessionPromise: Promise.resolve({
				closed: Promise.resolve({ code: 9, reason: "done" }),
				close() {},
			} as never),
			getState: () => state,
			setState: (s) => {
				transitions.push(s);
				state = s;
			},
			setSession: () => {},
			getPendingCloseInfo: () => null,
			isClosedWhileConnecting: () => failed,
			setFailConnecting: (fn) => {
				fail = fn;
			},
		});
		if (failed) fail(new Error("cancelled") as never);
		await Promise.allSettled([signals.ready, signals.closed]);
		await Promise.resolve();
		expect(transitions).toEqual(failed ? ["failed"] : ["connected", "closed"]);
	}
});

test("connection byte counters prefer transport values and fall back only when absent", async () => {
	const counters = {
		bytesSent: 11,
		bytesReceived: 12,
		datagramsOut: 0,
		datagramsIn: 0,
	};
	for (const live of [true, false]) {
		const stats = await buildTransportConnectionStats(
			"connected",
			Promise.resolve({
				_connectionStats: () =>
					live
						? {
								bytesSent: 19,
								bytesReceived: 23,
								packetsSent: 3,
								packetsReceived: 4,
								rttMs: 5,
								packetsLost: 2,
								datagramsDroppedIncoming: 7,
							}
						: null,
			} as never),
			counters,
		);
		expect([
			stats.bytesSent,
			stats.bytesReceived,
			stats.packetsSent,
			stats.packetsReceived,
			stats.smoothedRtt,
			stats.packetsLost,
			stats.datagrams.droppedIncoming,
		]).toEqual(
			live ? [19, 23, 3, 4, 5, 2, 7] : [11, 12, 0, 0, undefined, undefined, 0],
		);
	}
});

test("server closure settles its own resolver once and keeps siblings", () => {
	const state = createServerDispatchState();
	const seen: unknown[] = [];
	state.closedResolvers.set("a", (info) => seen.push(info));
	state.closedResolvers.set("b", () => seen.push("wrong"));
	const dispatch = createServerSessionDispatcher({ state } as never);
	dispatch([
		{ name: "session_closed", id: "a", code: 77, reason: "done" },
		{ name: "session_closed", id: "a", code: 88 },
	]);
	expect(seen).toEqual([{ code: 77, reason: "done" }]);
	expect([...state.closedResolvers.keys()]).toEqual(["b"]);
});

test("idle native streams warn once for actual capacity refusals, never ordinary failures", async () => {
	const warnings: unknown[] = [];
	const watch = new SessionIdleStreams(
		{
			id: "s",
			peerIp: "localhost",
			peerPort: 443,
			metricsSnapshot: () => ({ streamsActive: 1 }),
		},
		{
			thresholdMs: 500,
			streamCap: 2,
			debug: false,
			log: (e) => warnings.push(e),
		},
	);
	const activity = new StreamActivity();
	watch.add(activity);
	activity.at = performance.now() - 501;
	expect(watch.count()).toBe(1);
	for (const cause of [
		nativeFailure("E_INTERNAL"),
		nativeFailure("E_LIMIT_EXCEEDED"),
		nativeFailure("E_LIMIT_EXCEEDED"),
	]) {
		await expect(
			watch.reportRefusals(() => Promise.reject(cause))(),
		).rejects.toBe(cause);
		expect(warnings).toHaveLength(cause.message === "E_INTERNAL" ? 0 : 1);
	}
	expect(warnings[0]).toMatchObject({
		level: "warn",
		msg: expect.stringContaining("500 ms"),
	});
	watch.end();
});

test("peer stream credit uses polling without waiting for local slots", async () => {
	let n = 0;
	const result = await openStreamWithWait(
		async () => {
			if (!n++)
				throw nativeFailure(
					"E_LIMIT_EXCEEDED: no stream credit from the peer",
					{ noPeerCredit: true },
				);
			return "opened";
		},
		{ waitUntilAvailable: true },
		1000,
		() => false,
		async () => {
			throw new Error("local waiter used");
		},
	);
	expect(result).toBe("opened");
	expect(n).toBe(2);
});

test("throwing receive callbacks return the exact host reservation only when present", () => {
	const failure = new Error("rejected");

	for (const hostToken of [undefined, 73]) {
		const payload = Uint8Array.of(42);
		for (const ev of [
			{ type: "datagram", conn: 1, sessionId: 0n, payload, hostToken },
			{
				type: "stream-data",
				conn: 1,
				stream: 2,
				payload,
				fin: false,
				hostToken,
			},
		] as const) {
			const tokens: number[] = [];
			const routed: unknown[][] = [];
			const fail = (kind: string, ...args: unknown[]) => {
				routed.push([kind, ...args]);
				throw failure;
			};
			let caught: unknown;
			try {
				dispatchDecodedWasmEvent(
					ev,
					{
						onDatagram: (...args) => fail("datagram", ...args),
						onStreamData: (...args) => fail("stream-data", ...args),
					},
					(token) => {
						tokens.push(token);
						return true;
					},
				);
			} catch (error) {
				caught = error;
			}
			expect(caught).toBe(failure);
			expect(routed, "route callback and token").toEqual([
				ev.type === "datagram"
					? ["datagram", 1, 0n, Uint8Array.of(42), hostToken]
					: ["stream-data", 1, 2, Uint8Array.of(42), false, hostToken],
			]);
			expect(tokens).toEqual(hostToken ? [73] : []);
		}
	}
});

test("a drained event queue stops polling immediately on the empty sentinel", () => {
	let polls = 0;
	const wasm = {
		wt_poll_transmits: () => new Uint8Array(),
		wt_poll_event: () => {
			if (++polls > 1) throw new Error("polled beyond end");
			return null;
		},
	};
	drainEndpointTransmitsAndEvents(
		wasm as never,
		1,
		{} as never,
		{},
		() => true,
		null,
		() => false,
	);
	expect(polls).toBe(1);
});

test("idle WASM counts include only the selected session's unused streams", () => {
	const streams = new ManagerStreamRegistry(
		{ endpoint: {} as never },
		(conn, handle) =>
			({
				conn,
				_activity: {
					idle: (_now: number, threshold: number) =>
						handle === 1 && threshold === 500,
				},
			}) as never,
	);
	streams.accept(1, 0n, 1, true, {} as never);
	expect(streams.idleCount(1, 0n, 500)).toBe(1);
	streams.accept(1, 0n, 2, false, {} as never);
	expect(streams.idleCount(1, 0n, 600)).toBe(0);
	expect(streams.idleCount(1, 4n, 500)).toBe(0);
});

test("UDP close reports details without adding a nested Error prefix", async () => {
	for (const cause of [new Error("failed"), "failed"]) {
		const closing = boundedUdpClose(
			() => {
				throw cause;
			},
			1000,
			"close",
		);
		await expect(closing).rejects.toMatchObject({
			code: "E_INTERNAL",
			message: "E_INTERNAL: close failed: failed",
			cause,
		});
		const error = await closing.catch((e: unknown) => e);
		expect((error as Error).cause, "UDP original close cause").toBe(cause);
	}
});

test("portable server passes the requested module and maps WASM diagnostic details", async () => {
	const supplied = {} as never;
	const seen: unknown[] = [];
	const spy = spyOn(wasmServer, "createServer").mockImplementation(
		async (opts) => {
			expect(opts.wasm).toBe(supplied);
			opts.log?.({ type: "limit_exceeded", detail: "full" });
			opts.log?.({ type: "connected", detail: 88 });
			return {
				address: { host: "localhost", port: 443 },
				close: async () => {},
			} as never;
		},
	);
	try {
		const srv = await createServer({
			backend: "wasm",
			port: 443,
			tls: { allowSelfSigned: true },
			wasmModule: supplied,
			onSession: () => {},
			log: (e) => seen.push(e),
		});
		await srv.close();
		expect(seen).toEqual([
			{
				type: "limit_exceeded",
				detail: "full",
				level: "warn",
				msg: "limit_exceeded: full",
			},
			{ type: "connected", detail: 88, level: "info", msg: "connected" },
		]);
	} finally {
		spy.mockRestore();
	}
});

test("late native acceptance already removed by shutdown cannot register a session", () => {
	const state = createServerDispatchState();
	state.closing = true;
	const attempts: string[] = [];
	class SessionHandle {
		constructor(id: string) {
			attempts.push(id);
			throw new Error("session already gone");
		}
	}
	const dispatch = createServerSessionDispatcher({
		state,
		native: { SessionHandle },
	} as never);
	dispatch([
		{ name: "session", id: "late", peerIp: "127.0.0.1", peerPort: 4433 },
	]);
	expect(attempts).toEqual(["late"]);
	expect(state.closedResolvers.size).toBe(0);
	expect(state.activeOnSessionCallbacks).toBe(0);
});

test("only the final session callback resolves and removes the shutdown waiter", async () => {
	const state = createServerDispatchState();
	const first = Promise.withResolvers<void>();
	const second = Promise.withResolvers<void>();
	const callbacks = [first, second];
	let index = 0;
	class SessionHandle {}
	const dispatch = createServerSessionDispatcher({
		state,
		native: { SessionHandle },
		opts: { onSession: () => callbacks[index++]?.promise },
	} as never);
	for (const id of ["one", "two"])
		dispatch([{ name: "session", id, peerIp: "127.0.0.1", peerPort: 4433 }]);
	expect(state.activeOnSessionCallbacks).toBe(2);
	state.closing = true;
	let drains = 0;
	state.onSessionDrainResolve = () => {
		drains++;
	};
	first.resolve();
	await Promise.resolve();
	expect(drains).toBe(0);
	expect(state.activeOnSessionCallbacks).toBe(1);
	second.resolve();
	await Promise.resolve();
	expect(drains).toBe(1);
	expect(state.onSessionDrainResolve).toBeNull();
	expect(state.activeOnSessionCallbacks).toBe(0);
	dispatch([
		{ name: "session_closed", id: "one" },
		{ name: "session_closed", id: "two" },
	]);
});

test("native CA conversion decodes only the supplied byte view", () => {
	const data = new TextEncoder().encode(
		"!-----BEGIN CERTIFICATE-----\nZg==\n-----END CERTIFICATE-----?",
	);
	expect(mapClientTlsOptions({ caPem: data.subarray(1, -1) })?.caPem).toBe(
		"-----BEGIN CERTIFICATE-----\nZg==\n-----END CERTIFICATE-----",
	);
});
