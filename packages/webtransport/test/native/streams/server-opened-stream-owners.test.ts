import { expect, test } from "bun:test";
import { WebTransportError } from "../../../src/index.js";
import { openReadSink } from "../../../src/native/addon.js";
import { sessionWebStreams } from "../../../src/native/server/server-internals.js";
import { ServerSessionStreams } from "../../../src/native/session/server-session-streams.js";
import { SessionIdleStreams } from "../../../src/native/session/session-idle.js";
import type { StreamSinkHandle } from "../../../src/sink/sink.js";
import { withTimeout } from "../../helpers/harness.js";

function serverPairs(
	createBidiStream: () => Promise<object>,
	wire: Promise<unknown>,
	thresholdMs = 0,
	isClosed = () => false,
) {
	const handle = {
		id: "s",
		peerIp: "127.0.0.1",
		peerPort: 0,
		metricsSnapshot: () => ({ streamsActive: 0 }),
		createBidiStream,
	};
	const idle = new SessionIdleStreams(handle, {
		thresholdMs,
		streamCap: 1,
		debug: false,
	});
	const streams = new ServerSessionStreams(
		handle as never,
		2000,
		isClosed,
		idle,
		wire,
	);
	const facade = {};
	streams.registerWebOpens(facade);
	const open = () =>
		withTimeout(
			sessionWebStreams(facade).createBidirectionalStream(),
			2000,
			"server bidi open",
		);
	return { streams, idle, open };
}

async function collectUntil(witnessed: () => boolean, label: string) {
	const deadline = performance.now() + 5000;
	while (!witnessed() && performance.now() < deadline) {
		await Bun.sleep(10);
		Bun.gc(true);
	}
	if (!witnessed()) throw new Error(`collection unconfirmed: ${label}`);
}

test("a retained sink's handle is disposed after wire close when its server-opened pair is collected", async () => {
	const total = 16;
	const wire = Promise.withResolvers<void>();
	const disposed: number[] = [];
	let opened = 0;
	let stopped = 0;
	const { streams, open } = serverPairs(async () => {
		const id = opened++;
		return {
			openReadSink: () => ({
				dataCapacity: 65536,
				flags: 0,
				monotonicAnchorUs: 0,
				wallAnchorUs: 0,
			}),
			sinkCloseBegin: () => {
				stopped++;
				return true;
			},
			sinkWaitExit: async () => true,
			sinkReleaseBuffer: () => true,
			dispose: () => disposed.push(id),
		};
	}, wire.promise);
	const collected = { active: 0, stopped: 0 };
	const probe = new FinalizationRegistry<keyof typeof collected>(
		(kind) => collected[kind]++,
	);
	const sinks: StreamSinkHandle[] = [];
	async function retainSink(kind: keyof typeof collected) {
		const pair = await open();
		// Once requested, this resource caches its writable. Its collection
		// confirms that the resource itself is no longer keeping the handle alive.
		probe.register(pair.writable, kind, streams);
		const sink = openReadSink(pair as never, { ringBytes: 65536 });
		if (kind === "stopped") await withTimeout(sink.close(), 2000, "stop sink");
		sinks.push(sink);
	}
	for (let i = 0; i < total; i++)
		await retainSink(i % 2 === 0 ? "active" : "stopped");
	await collectUntil(
		() => collected.active > 0 && collected.stopped > 0,
		"active and stopped sinks' resources",
	);
	probe.unregister(streams);
	expect(stopped).toBe(total / 2);

	streams.end();
	await Bun.sleep(0);
	const beforeWireClose = disposed.length;
	wire.resolve();
	await Bun.sleep(0);
	const afterWireClose = [...disposed].sort((a, b) => a - b);
	await withTimeout(
		Promise.all(sinks.map((sink) => sink.close())),
		2000,
		"close retained sinks",
	);
	expect(beforeWireClose).toBe(0);
	expect(afterWireClose).toEqual(Array.from({ length: total }, (_, i) => i));
	expect(stopped).toBe(total);
}, 12000);

test("either half of a server-opened bidi keeps its idle activity registered", async () => {
	const { streams, idle, open } = serverPairs(
		async () => ({}),
		Promise.resolve(),
		1,
	);
	const whole = await open();
	const halves: (ReadableStream | WritableStream)[] = [];
	const collected = { readable: 0, writable: 0, resource: 0 };
	const probe = new FinalizationRegistry<keyof typeof collected>(
		(kind) => collected[kind]++,
	);
	async function retainHalf(side: "readable" | "writable") {
		const pair = await open();
		probe.register(pair, side, streams);
		// The resource caches this writable while either half keeps it alive.
		probe.register(pair.writable, "resource", streams);
		halves.push(pair[side]);
	}
	for (let i = 0; i < 8; i++) {
		await retainHalf("readable");
		await retainHalf("writable");
	}
	const total = halves.length + 1;
	await collectUntil(
		() => collected.readable > 0 && collected.writable > 0,
		"outer pairs with retained halves",
	);
	expect(idle.count()).toBe(total);
	halves.length = 0;
	await collectUntil(
		() => collected.resource > 0,
		"resources after both halves are dropped",
	);
	probe.unregister(streams);
	const remaining = idle.count();
	expect(remaining).toBeGreaterThanOrEqual(1);
	expect(remaining).toBeLessThanOrEqual(total - collected.resource);
	await withTimeout(whole.readable.cancel(), 2000, "retained readable cancel");
	await withTimeout(whole.writable.close(), 2000, "retained writable close");
	streams.end();
	idle.end();
}, 12000);

test("server refuses stream opens before allocation once its session ends", async () => {
	let attempts = 0;
	const { open } = serverPairs(
		async () => {
			attempts++;
			return {};
		},
		Promise.resolve(),
		0,
		() => true,
	);
	const refusal = await open().then(
		() => null,
		(e) => e,
	);
	expect(
		refusal,
		"closed server stream opens reject with WebTransportError",
	).toBeInstanceOf(WebTransportError);
	expect(refusal).toMatchObject({ code: "E_SESSION_CLOSED" });
	expect(attempts).toBe(0);
});

test("server disposal waits for wire close when a pending web stream open races shutdown", async () => {
	let ended = false;
	const wire = Promise.withResolvers<void>();
	const pending = Promise.withResolvers<object>();
	const opened = Promise.withResolvers<void>();
	const { open } = serverPairs(
		() => {
			opened.resolve();
			return pending.promise;
		},
		wire.promise,
		0,
		() => ended,
	);
	const result = open();
	await withTimeout(opened.promise, 1000, "started native open");
	ended = true;
	let disposed = 0;
	pending.resolve({
		dispose() {
			disposed++;
		},
	});
	await expect(result).rejects.toMatchObject({ code: "E_SESSION_CLOSED" });
	expect(disposed).toBe(0);
	wire.resolve();
	await Bun.sleep(0);
	expect(disposed).toBe(1);
});
