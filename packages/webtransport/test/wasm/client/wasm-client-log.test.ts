import { afterAll, describe, expect, test } from "bun:test";
import { createServer as createNativeServer } from "../../../src/index.js";
import type { LogEvent } from "../../../src/shared/user-log.js";
import { connectWasm } from "../../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { childResult, runChild } from "../../helpers/child.js";
import { sleep, withTimeout } from "../../helpers/harness.js";
import { nextRelayPort } from "../../helpers/network.js";
import {
	loadWasmModule,
	wasmAvailable,
	wasmPkgPath,
} from "../../helpers/wasm-availability.js";

// The cross-engine parity of these events (same scenario table, same
// `{ level, msg }` sequence) is pinned in
// cross-engine/engine-parity-session.test.ts; this file covers what that
// table cannot: debug fields, pooled routing, a throwing
// callback, a native server's shutdown, option validation and process exit.

const WAIT_MS = 5000;
const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);
const cleanup: (() => unknown)[] = [];
afterAll(async () => {
	for (const fn of cleanup.reverse()) {
		await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup").catch(
			() => {},
		);
	}
});

async function wasmServer(limits: Record<string, number> = {}) {
	const relay = new InMemoryRelay();
	const addr = { address: "127.0.0.1", port: nextRelayPort(11100, 500) };
	const server = await createWasmServer({
		host: addr.address,
		port: addr.port,
		tls: { allowSelfSigned: true },
		limits,
		wasm,
		bind: async () => relay.endpoint(addr),
		onSession: () => {},
	});
	cleanup.push(() => server.close());
	const connect = async (
		opts: Record<string, unknown>,
		local = { address: "127.0.0.1", port: nextRelayPort(11600, 500) },
	) => {
		const { session, manager } = await withTimeout(
			connectWasm(
				wasm,
				relay.endpoint(local),
				"localhost",
				`${local.address}:${local.port}`,
				`${addr.address}:${addr.port}`,
				{ certHashBase64: server.certHashBase64, ...opts },
			),
			WAIT_MS,
			"wasm connect",
		);
		cleanup.push(() => manager.close());
		managers.set(session, manager);
		return session;
	};
	const managers = new Map<unknown, unknown>();
	return { server, addr, connect, managers };
}

function collector() {
	const events: LogEvent[] = [];
	return { events, log: (e: LogEvent) => void events.push(e) };
}

describe.skipIf(!wasmAvailable)("wasm client log events", () => {
	test("debug adds the session fields to session events and the target and error to a connect failure", async () => {
		const { addr, connect } = await wasmServer();
		const plain = collector();
		const s1 = await connect({
			log: plain.log,
			limits: { maxStreamsPerSessionUni: 0 },
		});
		expect(() => s1.createUnidirectionalStream()).toThrow("E_LIMIT_EXCEEDED");
		expect(plain.events).toStrictEqual([
			{
				level: "warn",
				msg: "limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)",
			},
		]);

		const detailed = collector();
		const s2 = await connect({
			log: detailed.log,
			debug: true,
			limits: { maxStreamsPerSessionBidi: 0 },
		});
		expect(() => s2.createBidirectionalStream()).toThrow("E_LIMIT_EXCEEDED");
		expect(detailed.events).toHaveLength(1);
		expect(detailed.events[0]).toMatchObject({
			level: "warn",
			msg: "limit exceeded: maxStreamsPerSessionBidi (E_LIMIT_EXCEEDED)",
			peerIp: addr.address,
			peerPort: addr.port,
		});
		expect(detailed.events[0]?.sessionId).toBe(`${s2.conn}:${s2.sessionId}`);

		const failed = collector();
		await expect(
			connect({
				log: failed.log,
				debug: true,
				certHashBase64: btoa("x".repeat(32)),
			}),
		).rejects.toMatchObject({ code: "E_TLS" });
		expect(failed.events).toHaveLength(1);
		expect(failed.events[0]?.msg).toStartWith(
			`connect failed to localhost:${addr.port}: E_TLS`,
		);
	}, 20_000);

	test("pooled connects sharing one endpoint each get only their own session's events", async () => {
		const { connect, managers } = await wasmServer({ maxSessions: 4 });
		const a = collector();
		const b = collector();
		// Pooling takes no pin, and the pool key includes the local address.
		const pooled = {
			allowPooling: true,
			certHashBase64: undefined,
			limits: { maxStreamsPerSessionUni: 0 },
		};
		const local = { address: "127.0.0.1", port: nextRelayPort(11600, 500) };
		const sa = await connect({ ...pooled, log: a.log }, local);
		const sb = await connect({ ...pooled, log: b.log }, local);
		expect(managers.get(sa)).toBeDefined();
		expect(managers.get(sa)).toBe(managers.get(sb));
		expect(() => sa.createUnidirectionalStream()).toThrow("E_LIMIT_EXCEEDED");
		expect(a.events.map((e) => e.msg)).toStrictEqual([
			"limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)",
		]);
		expect(b.events).toStrictEqual([]);
		expect(() => sb.createUnidirectionalStream()).toThrow("E_LIMIT_EXCEEDED");
		expect(a.events).toHaveLength(1);
		expect(b.events).toStrictEqual(a.events);
	}, 20_000);

	test("a throwing callback breaks neither the connect nor the session", async () => {
		const { connect } = await wasmServer();
		let calls = 0;
		const session = await connect({
			log: () => {
				calls++;
				throw new Error("callback bug");
			},
			limits: { maxStreamsPerSessionUni: 0 },
		});
		expect(() => session.createUnidirectionalStream()).toThrow(
			"E_LIMIT_EXCEEDED",
		);
		expect(calls).toBe(1);
		const bidi = session.createBidirectionalStream();
		expect(bidi.write(Uint8Array.of(1))).toBe(1);
	}, 20_000);

	test("a stream write that times out waiting for credit is logged once", async () => {
		const { connect } = await wasmServer({ maxQueuedBytesPerStream: 4096 });
		const { events, log } = collector();
		const session = await connect({
			log,
			limits: { backpressureTimeoutMs: 100 },
		});
		for (let i = 0; i < 2; i++) {
			const stream = session.createUnidirectionalStream();
			await expect(
				withTimeout(stream.writeAll(new Uint8Array(1 << 20)), WAIT_MS, "write"),
			).rejects.toMatchObject({ code: "E_BACKPRESSURE_TIMEOUT" });
		}
		expect(events).toStrictEqual([
			{
				level: "warn",
				msg: "backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)",
			},
		]);
	}, 20_000);

	test("log and debug are validated like native connect()", async () => {
		const { connect } = await wasmServer();
		await expect(connect({ log: "nope" })).rejects.toMatchObject({
			code: "E_INVALID_ARGUMENT",
			message: "E_INVALID_ARGUMENT: log must be a function",
		});
		await expect(connect({ debug: 1 })).rejects.toMatchObject({
			code: "E_INVALID_ARGUMENT",
			message: "E_INVALID_ARGUMENT: debug must be a boolean",
		});
	});

	test("a native server's shutdown is logged as on a native client", async () => {
		const cert = JSON.parse(
			wasm.wt_generate_cert(
				"localhost",
				14,
				Math.floor(Date.now() / 1000) - 60,
			),
		) as { certPem: string; keyPem: string; hashBase64: string };
		const server = createNativeServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: () => {},
		});
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		const { events, log } = collector();
		const { session, manager } = await withTimeout(
			connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${server.address.port}`,
				{ certHashBase64: cert.hashBase64, log },
			),
			WAIT_MS,
			"wasm connect",
		);
		cleanup.push(() => manager.close());
		await withTimeout(server.close(), WAIT_MS, "server close");
		await withTimeout(session.closed, WAIT_MS, "session closed");
		await sleep(50);
		expect(events).toStrictEqual([
			{
				level: "info",
				msg: "session closed: the server is shutting down (E_SERVER_CLOSING)",
			},
		]);
	}, 20_000);
});

describe.skipIf(!wasmAvailable)(
	"a logging wasm client process exits on its own",
	() => {
		const CHILD = (pin: string) => `
const { connectWasm, createWasmServer } = await import(${JSON.stringify(
			new URL("../../../src/wasm/api.ts", import.meta.url).pathname,
		)});
const { InMemoryRelay } = await import(${JSON.stringify(
			new URL("../../../src/wasm/transport/wasm-relay.ts", import.meta.url)
				.pathname,
		)});
const wasm = await import(${JSON.stringify(wasmPkgPath)});
const relay = new InMemoryRelay();
const server = createWasmServer(wasm, relay.endpoint({ address: "127.0.0.1", port: 4433 }), () => {}, "127.0.0.1:4433", "127.0.0.1:5544", {});
const events = [];
let outcome;
try {
	const { session, manager } = await connectWasm(wasm, relay.endpoint({ address: "127.0.0.1", port: 5544 }), "localhost", "127.0.0.1:5544", "127.0.0.1:4433", { log: (e) => events.push(e.msg)${pin} });
	session.close();
	await session.closed;
	await manager.close();
	outcome = { connected: true };
} catch (err) {
	outcome = { code: err?.code };
}
server.close();
report({ ...outcome, events });
`;

		test("after a successful connect and a close", async () => {
			const run = await runChild(CHILD(""), {}, 20_000);
			expect(childResult(run)).toEqual({ connected: true, events: [] });
		}, 30_000);

		test("after a failed connect", async () => {
			const run = await runChild(
				CHILD(`, certHashBase64: ${JSON.stringify(btoa("x".repeat(32)))}`),
				{},
				20_000,
			);
			expect(childResult(run)).toEqual({
				code: "E_TLS",
				events: ["connect failed: E_TLS"],
			});
		}, 30_000);
	},
);
