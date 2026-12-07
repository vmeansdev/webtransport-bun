/**
 * Engine conformance: every case runs through `/portable` `createServer` (and
 * each engine's W3C client facade where it needs a client) on BOTH engines and
 * asserts the two normalised results are equal. A case never hard-codes what
 * the right answer is unless it sets `expected`; the point is that native and
 * wasm cannot drift apart again without this file going red.
 *
 * Adding a case: push `{ name, run }` onto `cases`, where `run(engine)` returns
 * a plain value. Wrap calls that may throw in `outcome()` so an error becomes
 * `{ error: { code, message } }` instead of failing the run.
 */
import { afterAll, describe, expect, test } from "bun:test";
import { connectWasm, WasmWebTransport } from "../src/backend.js";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../src/index.js";
import {
	createServer,
	type PortableCreateServerOptions,
	type PortableServer,
	type PortableServerSession,
} from "../src/portable.js";
import { createServer as createWasmRootServer } from "../src/wasm-create-server.js";
import { InMemoryRelay } from "../src/wasm-relay.js";
import { nativeToWebTransportLike } from "../src/webtransport-like-native.js";
import { wasmToWebTransportLike } from "../src/webtransport-like-wasm.js";
import { generateLocalhostCert } from "./helpers/certs.js";
import { sleep, withTimeout } from "./helpers/harness.js";
import { nextPort } from "./helpers/network.js";
import { loadWasmModule, wasmAvailable } from "./helpers/wasm-availability.js";

type Engine = "native" | "wasm";

type ClientTransport = WebTransport | WasmWebTransport;

type Rig = {
	engine: Engine;
	server: PortableServer;
	/** The next session the server accepted, bounded. */
	session(): Promise<PortableServerSession>;
	/** Open a W3C client facade to this rig's server and await `ready`. */
	open(): Promise<ClientTransport>;
	close(): Promise<void>;
};

type ServerOptions = Partial<
	Omit<PortableCreateServerOptions, "backend" | "onSession" | "tls">
>;

type ParityCase = {
	name: string;
	run(engine: Engine): Promise<unknown>;
	/** Optionally pin the shared answer too, not only equality. */
	expected?: unknown;
};

const WAIT_MS = 5000;

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the native test certificate");
afterAll(() => cert.cleanup());
const nativeTls = { certPem: cert.certPem, keyPem: cert.keyPem };

const wasmModule = wasmAvailable ? await loadWasmModule() : null;

async function startRig(
	engine: Engine,
	opts: ServerOptions = {},
): Promise<Rig> {
	const accepted: PortableServerSession[] = [];
	const waiters: ((s: PortableServerSession) => void)[] = [];
	const onSession = (s: PortableServerSession) => {
		const waiter = waiters.shift();
		if (waiter) waiter(s);
		else accepted.push(s);
	};
	const session = () => {
		const ready = accepted.shift();
		const next = ready
			? Promise.resolve(ready)
			: new Promise<PortableServerSession>((r) => waiters.push(r));
		return withTimeout(next, WAIT_MS, `${engine} server session`);
	};
	const clients: { close(): void }[] = [];

	if (engine === "native") {
		const port = nextPort(31000, 2000);
		const server = await createServer({
			host: "127.0.0.1",
			port,
			...opts,
			backend: "native",
			tls: nativeTls,
			onSession,
		});
		return {
			engine,
			server,
			session,
			async open() {
				const wt = new WebTransport(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { insecureSkipVerify: true },
					},
				);
				clients.push(wt);
				await withTimeout(wt.ready, WAIT_MS, "native client ready");
				return wt;
			},
			async close() {
				for (const c of clients) c.close();
				await withTimeout(server.close(), WAIT_MS, "native server close");
			},
		};
	}

	if (!wasmModule) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const serverAddr = { address: "127.0.0.1", port: nextPort(33000, 2000) };
	const server = await createServer({
		host: serverAddr.address,
		port: serverAddr.port,
		...opts,
		backend: "wasm",
		tls: { allowSelfSigned: true },
		wasmModule,
		wasmBind: async () => relay.endpoint(serverAddr),
		onSession,
	});
	return {
		engine,
		server,
		session,
		async open() {
			const clientAddr = { address: "127.0.0.1", port: nextPort(35000, 2000) };
			const { session: wasmSession, manager } = await withTimeout(
				connectWasm(
					wasmModule,
					relay.endpoint(clientAddr),
					"localhost",
					`${clientAddr.address}:${clientAddr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				),
				WAIT_MS,
				"wasm client connect",
			);
			clients.push(manager);
			return new WasmWebTransport(wasmSession);
		},
		async close() {
			for (const c of clients) c.close();
			await withTimeout(server.close(), WAIT_MS, "wasm server close");
		},
	};
}

async function withRig<T>(
	engine: Engine,
	opts: ServerOptions,
	fn: (rig: Rig) => Promise<T>,
): Promise<T> {
	const rig = await startRig(engine, opts);
	try {
		return await fn(rig);
	} finally {
		await rig.close();
	}
}

type Outcome =
	| { ok: unknown }
	| { error: { code: string | null; message: string } };

function describeError(error: unknown): {
	code: string | null;
	message: string;
} {
	if (error instanceof Error) {
		const code = (error as { code?: unknown }).code;
		return {
			code: typeof code === "string" ? code : null,
			message: error.message,
		};
	}
	return { code: null, message: String(error) };
}

/** Run `fn` and fold a sync throw or a rejection into the result. */
async function outcome(fn: () => unknown): Promise<Outcome> {
	try {
		const value = await fn();
		return { ok: value === undefined ? "undefined" : value };
	} catch (error) {
		return { error: describeError(error) };
	}
}

/** `"settled"` if `promise` settles within `ms`, else `"pending"`. */
async function settledWithin(promise: Promise<unknown>, ms: number) {
	const settled = promise.then(
		() => "settled" as const,
		() => "settled" as const,
	);
	return Promise.race([settled, sleep(ms).then(() => "pending" as const)]);
}

const BAD_CLOSE_VALUES: [string, unknown][] = [
	["string code", "7"],
	["negative code", -1],
	["fractional code", 1.5],
	["NaN code", Number.NaN],
	["code above u32", 2 ** 32 + 5],
];
const BAD_REASONS: [string, unknown][] = [
	["3000-char reason", "x".repeat(3000)],
	["non-string reason", 5],
];

/**
 * Start each engine's root server with `limits` and report whether it was
 * accepted. `/portable` declares only three limits, so the range case goes
 * through the root entry points, which take every field.
 */
async function rootServerAccepts(
	engine: Engine,
	limits: Record<string, number>,
): Promise<Outcome> {
	return outcome(async () => {
		if (engine === "native") {
			const server = createNativeRootServer({
				host: "127.0.0.1",
				port: 0,
				tls: nativeTls,
				limits,
				onSession: () => {},
			});
			await withTimeout(server.close(), WAIT_MS, "native root close");
			return "accepted";
		}
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const addr = { address: "127.0.0.1", port: nextPort(37000, 2000) };
		const server = await createWasmRootServer({
			host: addr.address,
			port: addr.port,
			tls: { allowSelfSigned: true },
			limits,
			wasm: wasmModule,
			bind: async () => relay.endpoint(addr),
			onSession: () => {},
		});
		await withTimeout(server.close(), WAIT_MS, "wasm root close");
		return "accepted";
	});
}

const U32_MAX = 0xffff_ffff;
const TIMER_MAX = 2_147_483_647;

/**
 * Boundary values per `limits` field. `base` sets companion fields so the
 * wasm-only cross-field checks (docs/SPEC.md, "Accepted limit ranges") stay
 * out of the way and the case compares the per-field ranges alone.
 */
const LIMIT_RANGES: {
	key: string;
	values: number[];
	base?: Record<string, number>;
}[] = [
	{ key: "maxSessions", values: [-1, 0, 1, 1.5, Number.NaN] },
	{ key: "maxHandshakesInFlight", values: [-1, 0, 1, 1.5] },
	{ key: "maxDatagramSize", values: [-1, 0, 1, 1200] },
	{
		key: "maxStreamsPerSessionBidi",
		values: [-1, 0, 1, 1.5, 65_536, 65_537],
		base: { maxStreamsGlobal: 65_536 },
	},
	{
		key: "maxStreamsPerSessionUni",
		values: [-1, 0, 1, 65_536, 65_537],
		base: { maxStreamsGlobal: 65_536 },
	},
	{
		key: "maxStreamsGlobal",
		values: [-1, 0, 1, 1.5],
		base: { maxStreamsPerSessionBidi: 0, maxStreamsPerSessionUni: 0 },
	},
	{
		key: "maxQueuedBytesGlobal",
		values: [-1, 0, 1, U32_MAX],
		base: { maxQueuedBytesPerSession: 0, maxQueuedBytesPerStream: 0 },
	},
	{
		key: "maxQueuedBytesPerSession",
		values: [-1, 0, 1, 1.5],
		base: { maxQueuedBytesPerStream: 0 },
	},
	{
		key: "maxQueuedBytesPerStream",
		values: [-1, 0, 1, Number.POSITIVE_INFINITY],
	},
	{
		key: "backpressureTimeoutMs",
		values: [-1, 0, 1, 99, 100, TIMER_MAX, TIMER_MAX + 1],
	},
	{
		key: "handshakeTimeoutMs",
		values: [0, 99, 100, TIMER_MAX, TIMER_MAX + 1],
		base: { idleTimeoutMs: TIMER_MAX },
	},
	{
		key: "idleTimeoutMs",
		values: [0, 999, 1000, TIMER_MAX, TIMER_MAX + 1],
		base: { handshakeTimeoutMs: 100 },
	},
];

const cases: ParityCase[] = [
	{
		name: "LIMIT_RANGES: every limits field accepts and refuses the same values",
		async run(engine) {
			const results: Record<string, Outcome> = {};
			for (const { key, values, base } of LIMIT_RANGES) {
				for (const value of values) {
					results[`${key}=${value}`] = await rootServerAccepts(engine, {
						...base,
						[key]: value,
					});
				}
			}
			return results;
		},
	},
	{
		name: "server session close(closeInfo) refuses malformed arguments",
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				const results: Record<string, Outcome> = {};
				for (const [label, code] of BAD_CLOSE_VALUES) {
					results[label] = await outcome(() =>
						session.close({ code } as { code: number }),
					);
				}
				for (const [label, reason] of BAD_REASONS) {
					results[label] = await outcome(() =>
						session.close({ reason } as { reason: string }),
					);
				}
				results["not an object"] = await outcome(() =>
					session.close("bye" as unknown as { code: number }),
				);
				const stillOpen = await settledWithin(session.closed, 100);
				session.close({ code: 42, reason: "bye" });
				const closed = await withTimeout(session.closed, WAIT_MS, "closed");
				client.close();
				return { results, stillOpen, closed };
			});
		},
	},
	{
		name: "client W3C close(closeInfo) refuses malformed arguments",
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				await rig.session();
				const results: Record<string, Outcome> = {};
				for (const [label, closeCode] of BAD_CLOSE_VALUES) {
					results[label] = await outcome(() =>
						client.close({ closeCode } as { closeCode: number }),
					);
				}
				for (const [label, reason] of BAD_REASONS) {
					results[label] = await outcome(() =>
						client.close({ reason } as { reason: string }),
					);
				}
				const stillOpen = await settledWithin(client.closed, 100);
				client.close({ closeCode: 7, reason: "done" });
				const closed = await withTimeout(client.closed, WAIT_MS, "closed");
				return { results, stillOpen, closed };
			});
		},
	},
	{
		name: "maxStreamsPerSessionBidi: 0 refuses every server-opened bidi stream",
		expected: { open: "E_LIMIT_EXCEEDED" },
		async run(engine) {
			return withRig(
				engine,
				{ limits: { maxStreamsPerSessionBidi: 0 } },
				async (rig) => {
					await rig.open();
					const session = await rig.session();
					const open = await outcome(async () => {
						await session.createBidirectionalStream();
						return "opened";
					});
					return { open: "error" in open ? open.error.code : open };
				},
			);
		},
	},
	{
		name: "oversize sendDatagram is refused with E_QUEUE_FULL",
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				const serverSend = await outcome(() =>
					session.sendDatagram(new Uint8Array(5000)),
				);
				const writer = client.datagrams.writable.getWriter();
				// W3C: an oversize write is discarded and resolves.
				const facadeWrite = await outcome(() =>
					writer.write(new Uint8Array(5000)),
				);
				writer.releaseLock();
				return { serverSend, facadeWrite };
			});
		},
	},
	{
		name: 'closed reports reason "" when no reason was given',
		async run(engine) {
			const serverClose = await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				session.close({ code: 5 });
				return {
					server: await withTimeout(session.closed, WAIT_MS, "server closed"),
					client: await withTimeout(client.closed, WAIT_MS, "client closed"),
				};
			});
			const clientClose = await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				client.close({ closeCode: 6, reason: "" });
				return {
					server: await withTimeout(session.closed, WAIT_MS, "server closed"),
					client: await withTimeout(client.closed, WAIT_MS, "client closed"),
				};
			});
			return { serverClose, clientClose };
		},
	},
	{
		name: "session metricsSnapshot keeps its last counters after close",
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				await rig.open();
				const session = await rig.session();
				for (let i = 0; i < 3; i++) {
					await session.sendDatagram(Uint8Array.of(i));
				}
				const stream = await session.createBidirectionalStream();
				const writer = stream.writable.getWriter();
				await writer.write(Uint8Array.of(1, 2, 3));
				writer.releaseLock();
				// queuedBytes before close depends on how far the write has
				// flushed, so only the settled fields are compared there.
				const { datagramsOut, streamsActive } = session.metricsSnapshot();
				session.close({ code: 1 });
				await withTimeout(session.closed, WAIT_MS, "server closed");
				return {
					before: { datagramsOut, streamsActive },
					after: session.metricsSnapshot(),
				};
			});
		},
	},
	{
		name: "createServer accepts IP literals only for host",
		async run(engine) {
			const results: Record<string, Outcome> = {};
			for (const host of ["not an ip", "localhost", "1.2.3", "fe80::1%en0"]) {
				results[host] = await outcome(() =>
					withRig(engine, { host }, async () => "accepted"),
				);
			}
			results["[::1]"] = await outcome(() =>
				withRig(
					engine,
					{ host: "[::1]" },
					async (rig) => rig.server.address.host,
				),
			);
			return results;
		},
	},
	{
		name: "WebTransportLike adapters expose getStats with the shared fields",
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const like =
					client instanceof WebTransport
						? nativeToWebTransportLike(client)
						: wasmToWebTransportLike(client);
				if (typeof like.getStats !== "function") return "no getStats";
				const stats = await withTimeout(like.getStats(), WAIT_MS, "getStats");
				return Object.fromEntries(
					(
						[
							"bytesSent",
							"bytesReceived",
							"packetsSent",
							"packetsReceived",
						] as const
					).map((key) => [key, typeof stats[key]]),
				);
			});
		},
	},
	{
		name: "/portable binds loopback when host is omitted",
		expected: { host: "127.0.0.1" },
		async run(engine) {
			return withRig(engine, { host: undefined }, async (rig) => ({
				host: rig.server.address.host,
			}));
		},
	},
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			if ("expected" in c) expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});
