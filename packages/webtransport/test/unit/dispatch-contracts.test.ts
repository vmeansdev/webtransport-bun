import { expect, spyOn, test } from "bun:test";
import { mirrorError } from "../../src/native/datagrams/datagram-mirror-core.js";
import { validateConnectUrl } from "../../src/native/options/validate-client.js";
import {
	diag,
	readGroupAsStreamBatchDiagnostics,
	resetReadGroupDiagnostics,
} from "../../src/native/recv/read-group-diag.js";
import { NativeClientSession } from "../../src/native/session/client-session.js";
import { isStreamCapRefusal } from "../../src/shared/stream-idle.js";
import { FrameCutter } from "../../src/sink/sink-frame-cutter.js";
import { connectWasm } from "../../src/wasm/client/connect.js";
import { __resetWasmClientPoolForTests } from "../../src/wasm/client/wasm-endpoint-pool.js";
import { openStreamWithWait } from "../../src/wasm/facade/wt-open.js";
import { WasmTransportManager } from "../../src/wasm/manager/manager.js";
import {
	awaitClientReady,
	withTicketStoreBound,
} from "../../src/wasm/manager/reservations.js";
import { createWasmServer } from "../../src/wasm/server/server.js";
import { SessionInboundQueues } from "../../src/wasm/session/session-inbound.js";
import { nativeFailure } from "../helpers/native-failure.js";

test("split header waits for its last byte before decoding length", () => {
	const cutter = new FrameCutter({
		headerBytes: 2,
		lengthWidth: 1,
		lengthOffset: 1,
		maxFrameBytes: 4,
	});
	expect(cutter.push(Uint8Array.of(9))).toEqual([]);
	expect(cutter.push(Uint8Array.of(3, 8))).toEqual([Uint8Array.of(9, 3, 8)]);
});
test("mirror diagnostics distinguish known failures from unexpected codes", () => {
	expect(mirrorError(1, "a", "send").message).toBe(
		"E_SESSION_CLOSED: send a failed",
	);
	expect(mirrorError(255, "b", "send").message).toBe(
		"E_INTERNAL: unknown mirror failure code 255",
	);
});
test("URL parse failures preserve parser detail without a nested error name", () => {
	let detail = "";
	try {
		new URL("bad url");
	} catch (e) {
		if (e instanceof Error) detail = e.message;
	}
	expect(detail.length).toBeGreaterThan(0);
	expect(() => validateConnectUrl("bad url")).toThrow(
		new Error(`E_INVALID_ARGUMENT: connect URL is invalid: ${detail}`),
	);
});
test("native session differentiates missing and available transport sizes", () => {
	for (const size of [undefined, 1234]) {
		const session = new NativeClientSession(
			(size ? { maxDatagramSize: () => size } : {}) as never,
			Promise.resolve(),
			Promise.resolve({ code: 0, reason: "" }),
		);
		expect(session._maxDatagramSize()).toBe(size ?? null);
	}
});
test("stream credit refusals prefer structured codes and actual error messages", async () => {
	expect(isStreamCapRefusal({ code: "E_LIMIT_EXCEEDED" })).toBe(true);
	expect(isStreamCapRefusal("E_QUEUE_FULL")).toBe(false);
	const refusal = Object.assign(nativeFailure("E_LIMIT_EXCEEDED"), {
		toString: () => "other",
	});
	expect(isStreamCapRefusal(refusal)).toBe(true);
	expect(
		await openStreamWithWait(
			() => {
				throw refusal;
			},
			() => "opened",
			{ waitUntilAvailable: true },
			500,
			() => false,
			false,
		),
	).toBe("opened");
});
test("read-group rates divide data plus terminal crossings by elapsed time", () => {
	const clock = spyOn(performance, "now").mockReturnValue(100);
	try {
		resetReadGroupDiagnostics();
		diag.dataEntries = 2;
		diag.terminalEntries = 1;
		expect(readGroupAsStreamBatchDiagnostics().crossingsPerSecond).toBe(0);
		clock.mockReturnValue(350);
		expect(readGroupAsStreamBatchDiagnostics()).toMatchObject({
			elapsedMs: 250,
			crossingsPerSecond: 12,
		});
	} finally {
		clock.mockRestore();
		resetReadGroupDiagnostics();
	}
});
test("inbound admission isolates each queue and resets only a refused bidirectional stream", () => {
	const errors: string[] = [];
	const q = new SessionInboundQueues(
		{
			options: {
				limits: { maxStreamsPerSessionUni: 1, maxStreamsPerSessionBidi: 2 },
			} as never,
			emitLog() {},
			_reportResourceError(error) {
				errors.push((error as Error).message);
			},
		},
		{} as never,
	);
	const events: string[] = [];
	for (const [i, bidi] of [true, false, true, false, true].entries())
		q.pushIncomingStream({
			bidi,
			stop: (code: number) => events.push(`stop-${i}-${code}`),
			reset: (code: number) => events.push(`reset-${i}-${code}`),
		} as never);
	expect(events).toEqual(["stop-3-0", "stop-4-0", "reset-4-0"]);
	expect(errors).toEqual([
		"E_LIMIT_EXCEEDED: maxStreamsPerSessionUni reached",
		"E_LIMIT_EXCEEDED: maxStreamsPerSessionBidi reached",
	]);
});
test("settling ticket and handshake operations release their own timers", async () => {
	const cleared = spyOn(globalThis, "clearTimeout");
	const scheduled = spyOn(globalThis, "setTimeout");
	try {
		const timerFor = (ms: number) =>
			scheduled.mock.results[
				scheduled.mock.calls.findIndex((args) => args[1] === ms)
			]?.value;
		expect(await withTicketStoreBound(Promise.resolve(8), 3333, "store")).toBe(
			8,
		);
		const first = timerFor(3333);
		expect(first).toBeDefined();
		expect(cleared.mock.calls.some(([timer]) => timer === first)).toBe(true);
		await awaitClientReady(
			{ ready: Promise.resolve() } as never,
			{ options: { limits: { handshakeTimeoutMs: 1111 } } } as never,
		);
		const second = timerFor(1611);
		expect(second).toBeDefined();
		expect(cleared.mock.calls.some(([timer]) => timer === second)).toBe(true);
	} finally {
		scheduled.mockRestore();
		cleared.mockRestore();
	}
});
test("only stalled handshakes force close their own session", async () => {
	const mgr = { options: { limits: { handshakeTimeoutMs: 100 } } } as never;
	let closes = 0;
	const close = () => {
		closes++;
	};
	await expect(
		awaitClientReady(
			{ ready: Promise.reject(new Error("peer refused")), close } as never,
			mgr,
		),
	).rejects.toThrow("peer refused");
	expect(closes).toBe(0);
	await expect(
		awaitClientReady(
			{ ready: new Promise<void>(() => {}), close } as never,
			mgr,
		),
	).rejects.toMatchObject({ code: "E_HANDSHAKE_TIMEOUT" });
	expect(closes).toBe(1);
});
test("WASM server forwards the configured logger and debug choice only when provided", () => {
	const calls: unknown[][] = [];
	const factory = spyOn(WasmTransportManager, "create").mockReturnValue({
		setLog: (...args: unknown[]) => calls.push(args),
	} as never);
	try {
		const log = () => {};
		for (const options of [{}, { log, debug: true }])
			createWasmServer(
				{} as never,
				{} as never,
				() => {},
				undefined,
				undefined,
				options,
			);
		expect(calls).toEqual([[log, true]]);
	} finally {
		factory.mockRestore();
	}
});
test("pooling binds effective authority port and CA identity at dial time", async () => {
	const factory = spyOn(WasmTransportManager, "create").mockImplementation(
		() =>
			({
				options: { limits: { handshakeTimeoutMs: 100 } },
				ownTransport() {},
				onClosed() {},
				rememberAuthority() {},
				async hydrateTicketsFromHost() {},
				async close() {},
				connectClient() {
					return { ready: Promise.resolve(), closed: Promise.resolve() };
				},
			}) as never,
	);
	try {
		const dial = async (authority: string, caPem?: string) =>
			(
				await connectWasm(
					{} as never,
					{} as never,
					authority,
					"127.0.0.1:1234",
					"127.0.0.1:5100",
					{ allowPooling: true, caPem },
				)
			).manager;
		const first = await dial("localhost", "A");
		expect(await dial("localhost:5100", "A")).toBe(first);
		expect(await dial("localhost:5101", "A")).not.toBe(first);
		expect(await dial("localhost", "B")).not.toBe(first);
		expect(await dial("localhost")).not.toBe(first);
	} finally {
		__resetWasmClientPoolForTests();
		factory.mockRestore();
	}
});

test("pool take forgets stale managers and eviction tolerates synchronous close failure", async () => {
	const pool = await import("../../src/wasm/client/wasm-endpoint-pool.js");
	pool.__resetWasmClientPoolForTests();
	pool.__setWasmClientPoolLimitForTests(1);
	let closed = 0;
	let staleCleanup = () => {};
	const stale = {
		isClosed: false,
		activeSessionCount: 0,
		onClosed(fn: () => void) {
			staleCleanup = fn;
		},
	};
	const replacement = {
		isClosed: false,
		activeSessionCount: 0,
		onClosed() {},
		close() {
			closed++;
			throw new Error("injected disposal failure");
		},
	};
	try {
		pool.wasmPoolPut("host", stale as never);
		stale.isClosed = true;
		expect(pool.wasmPoolTake("host")).toBeUndefined();
		expect(pool.wasmClientPoolMetricsSnapshot()).toEqual({
			hits: 0,
			misses: 1,
			evictions: 0,
			size: 0,
		});
		pool.wasmPoolPut("host", replacement as never);
		staleCleanup();
		expect(pool.wasmPoolTake("host")).toBe(replacement as never);
		pool.wasmPoolRelease(replacement as never);
		pool.wasmPoolRelease(replacement as never);
		pool.wasmPoolMakeRoom();
		expect(closed).toBe(1);
		expect(pool.wasmClientPoolMetricsSnapshot()).toEqual({
			hits: 1,
			misses: 1,
			evictions: 1,
			size: 0,
		});
	} finally {
		pool.__setWasmClientPoolLimitForTests(undefined);
		pool.__resetWasmClientPoolForTests();
	}
});
