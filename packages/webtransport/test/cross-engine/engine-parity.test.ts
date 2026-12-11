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
import {
	connectWasm,
	normalizeWasmEndpointOptions,
	type WasmConnectOptions,
	WasmWebTransport,
} from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	connect as connectNative,
	createServer as createNativeRootServer,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import {
	createServer,
	type PortableCreateServerOptions,
	type PortableServer,
	type PortableServerSession,
} from "../../src/portable.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import {
	InMemoryRelay,
	type UdpTransport,
} from "../../src/wasm/transport/wasm-relay.js";
import { nativeToWebTransportLike } from "../../src/native/facade/webtransport-like-native.js";
import { wasmToWebTransportLike } from "../../src/wasm/facade/webtransport-like-wasm.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import {
	nextWithTimeout,
	readWithTimeout,
	sleep,
	withTimeout,
} from "../helpers/harness.js";
import { nextPort } from "../helpers/network.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";

type ClientTransport = WebTransport | WasmWebTransport;

type Rig = {
	engine: Engine;
	server: PortableServer;
	/** The next session the server accepted, bounded. */
	session(): Promise<PortableServerSession>;
	/** Open a W3C client facade to this rig's server and await `ready`. */
	open(): Promise<ClientTransport>;
	/**
	 * Same as `open`, through a path `cut()` silences in both directions, with
	 * a 1 s client idle timeout (the effective QUIC idle timeout of both ends).
	 */
	openCuttable(): Promise<{ client: ClientTransport; cut(): void }>;
	/**
	 * Connect with `congestionControl: "throughput"` and wrap the session in
	 * the engine's W3C facade with `options` (`new WebTransport(session, …)` /
	 * `new WasmWebTransport(session, …)`).
	 */
	wrapSession(
		options: Record<string, unknown>,
		limits?: Record<string, number>,
	): Promise<ClientTransport>;
	/**
	 * The engine's own client session: `connect()` / `connectWasm()`, with
	 * `log`, `debug` and `limits` passed through; `untrusted` connects
	 * without trusting the server's certificate.
	 */
	openRoot(options?: RootClientOptions): Promise<StreamOpener>;
	close(): Promise<void>;
};

type RootClientOptions = {
	log?: (event: { level: string; msg: string }) => void;
	debug?: boolean;
	limits?: Record<string, number>;
	untrusted?: boolean;
	/** Connect through a path the function it is handed silences. */
	onCut?: (cut: () => void) => void;
};

type ServerOptions = Partial<
	Omit<PortableCreateServerOptions, "backend" | "onSession" | "tls">
>;

type ParityCase = {
	name: string;
	run(engine: Engine): Promise<unknown>;
	/** Optionally pin the shared answer too, not only equality. */
	expected?: unknown;
	/** The engines are known to differ here; names the phase that fixes it.
	 * With `expected` set, `wasmMatchesExpected` still pins the wasm side. */
	knownDivergence?: string;
	wasmMatchesExpected?: boolean;
};

const WAIT_MS = 5000;
const IDLE_LIMITS = { idleTimeoutMs: 1000, handshakeTimeoutMs: 500 };

/** A loopback UDP forwarder for one client that drops everything once cut. */
async function cutProxy(targetPort: number) {
	let cut = false;
	let peer: { port: number; address: string } | null = null;
	const front = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_socket, data, port, address) {
				peer = { port, address };
				if (!cut) back.send(data, targetPort, "127.0.0.1");
			},
		},
	});
	const back = await Bun.udpSocket({
		socket: {
			data(_socket, data) {
				if (!cut && peer) front.send(data, peer.port, peer.address);
			},
		},
	});
	return {
		port: front.port,
		cut() {
			cut = true;
		},
		close() {
			front.close();
			back.close();
		},
	};
}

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
		const port = nextPort(6000, 1000);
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
			async openCuttable() {
				const proxy = await cutProxy(server.address.port);
				clients.push(proxy);
				const wt = new WebTransport(`https://127.0.0.1:${proxy.port}`, {
					tls: { insecureSkipVerify: true },
					limits: IDLE_LIMITS,
				});
				clients.push(wt);
				await withTimeout(wt.ready, WAIT_MS, "native client ready");
				return { client: wt, cut: proxy.cut };
			},
			async wrapSession(options, limits) {
				const session = await withTimeout(
					connectNative(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
						congestionControl: "throughput",
						...(limits ? { limits } : {}),
					}),
					WAIT_MS,
					"native connect",
				);
				clients.push(session);
				return new WebTransport(session, options as never);
			},
			async openRoot(options = {}) {
				const { untrusted, onCut, ...rest } = options;
				let port = server.address.port;
				if (onCut) {
					const proxy = await cutProxy(port);
					clients.push(proxy);
					onCut(proxy.cut);
					port = proxy.port;
				}
				const session = await withTimeout(
					connectNative(`https://127.0.0.1:${port}`, {
						...(untrusted ? {} : { tls: { insecureSkipVerify: true } }),
						...rest,
					}),
					WAIT_MS,
					"native connect",
				);
				clients.push(session);
				return session as unknown as StreamOpener;
			},
			async close() {
				for (const c of clients) c.close();
				await withTimeout(server.close(), WAIT_MS, "native server close");
			},
		};
	}

	if (!wasmModule) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const serverAddr = { address: "127.0.0.1", port: nextPort(7100, 1000) };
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
	const connect = async (
		wrap: (transport: UdpTransport) => UdpTransport,
		limits?: WasmConnectOptions["limits"],
		facade: (
			session: Awaited<ReturnType<typeof connectWasm>>["session"],
		) => WasmWebTransport = (session) => new WasmWebTransport(session),
		congestionControl?: WasmConnectOptions["congestionControl"],
		extra: WasmConnectOptions = {},
	) => {
		const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const { session: wasmSession, manager } = await withTimeout(
			connectWasm(
				wasmModule,
				wrap(relay.endpoint(addr)),
				"localhost",
				`${addr.address}:${addr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
				{
					certHashBase64: server.certHashBase64,
					limits,
					congestionControl,
					...extra,
				},
			),
			WAIT_MS,
			"wasm client connect",
		);
		clients.push(manager);
		const client = facade(wasmSession);
		await withTimeout(client.ready, WAIT_MS, "wasm client ready");
		return { client };
	};
	return {
		engine,
		server,
		session,
		async open() {
			return (await connect((transport) => transport)).client;
		},
		async openCuttable() {
			let cut = false;
			const { client } = await connect(
				(inner) => ({
					send(data, dest) {
						if (!cut) inner.send(data, dest);
					},
					onPacket(cb) {
						inner.onPacket((data, source) => {
							if (!cut) cb(data, source);
						});
					},
				}),
				IDLE_LIMITS,
			);
			return {
				client,
				cut() {
					cut = true;
				},
			};
		},
		async wrapSession(options, limits) {
			const { client } = await connect(
				(transport) => transport,
				limits,
				(session) => new WasmWebTransport(session, options as never),
				"throughput",
			);
			return client;
		},
		async openRoot(options = {}) {
			const { untrusted, limits, onCut, ...rest } = options;
			let cut = false;
			onCut?.(() => {
				cut = true;
			});
			const { client } = await connect(
				(inner) => ({
					send(data, dest) {
						if (!cut) inner.send(data, dest);
					},
					onPacket(cb) {
						inner.onPacket((data, source) => {
							if (!cut) cb(data, source);
						});
					},
				}),
				limits as WasmConnectOptions["limits"],
				(session) => session as unknown as WasmWebTransport,
				undefined,
				{
					...rest,
					// A pin no certificate matches: the handshake fails with E_TLS.
					...(untrusted ? { certHashBase64: btoa("x".repeat(32)) } : {}),
				} as WasmConnectOptions,
			);
			return client as unknown as StreamOpener;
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
function rootServerAccepts(
	engine: Engine,
	limits: Record<string, number>,
): Promise<Outcome> {
	return rootServerWith(engine, { limits });
}

/** Start each engine's root server with `extra` options, then close it. */
async function rootServerWith(
	engine: Engine,
	extra: Record<string, unknown>,
): Promise<Outcome> {
	return outcome(async () => {
		if (engine === "native") {
			const server = createNativeRootServer({
				host: "127.0.0.1",
				port: 0,
				tls: nativeTls,
				onSession: () => {},
				...extra,
			});
			await withTimeout(server.close(), WAIT_MS, "native root close");
			return "accepted";
		}
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const addr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
		const server = await createWasmRootServer({
			host: addr.address,
			port: addr.port,
			tls: { allowSelfSigned: true },
			wasm: wasmModule,
			bind: async () => relay.endpoint(addr),
			onSession: () => {},
			...extra,
		});
		await withTimeout(server.close(), WAIT_MS, "wasm root close");
		return "accepted";
	});
}

/** Options set to `null` that each engine used to read as omitted. */
const NULL_SERVER_OPTIONS: [string, Record<string, unknown>][] = [
	["host", { host: null }],
	["congestionControl", { congestionControl: null }],
	["limits.maxSessions", { limits: { maxSessions: null } }],
	["rateLimits.handshakesBurst", { rateLimits: { handshakesBurst: null } }],
	["rateLimits.streamsPerSec", { rateLimits: { streamsPerSec: null } }],
	["tls.serverName", { tls: { ...nativeTls, serverName: null } }],
];

/**
 * Connect two W3C clients to each engine's root server under
 * `maxSessions: 1` (`/portable` does not take that limit). Reports how the
 * second connect fails and whether the first session is still open.
 */
async function overSessionCap(
	engine: Engine,
	refusal: {
		limits?: Record<string, number>;
		rateLimits?: Record<string, number>;
	} = { limits: { maxSessions: 1 } },
	scenario: (
		open: () => Promise<ClientTransport>,
		server: RootServerView,
	) => Promise<unknown> = secondIsRefused,
) {
	const { limits, rateLimits } = refusal;
	const clients: ClientTransport[] = [];
	let open: () => Promise<ClientTransport>;
	let close: () => Promise<void>;
	let view: RootServerView;
	if (engine === "native") {
		const port = nextPort(10100, 1000);
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port,
			tls: nativeTls,
			limits,
			rateLimits,
			onSession: () => {},
		});
		open = async () => {
			const wt = new WebTransport(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			clients.push(wt);
			await withTimeout(wt.ready, WAIT_MS, "native client ready");
			return wt;
		};
		close = () => withTimeout(server.close(), WAIT_MS, "native root close");
		view = {
			metricsSnapshot: () => server.metricsSnapshot(),
			tlsSnapshot: () => server.tlsSnapshot(),
			setUnknownSniPolicy: (policy) => server.setUnknownSniPolicy(policy),
			close,
		};
	} else {
		const wasm = wasmModule;
		if (!wasm) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
		const server = await createWasmRootServer({
			host: serverAddr.address,
			port: serverAddr.port,
			tls: { allowSelfSigned: true },
			limits,
			rateLimits,
			wasm,
			bind: async () => relay.endpoint(serverAddr),
			onSession: () => {},
		});
		const managers: { close(): void }[] = [];
		open = async () => {
			const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
			const { session, manager } = await withTimeout(
				connectWasm(
					wasm,
					relay.endpoint(addr),
					"localhost",
					`${addr.address}:${addr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				),
				WAIT_MS,
				"wasm client connect",
			);
			managers.push(manager);
			const wt = new WasmWebTransport(session);
			clients.push(wt);
			return wt;
		};
		close = async () => {
			for (const m of managers) m.close();
			await withTimeout(server.close(), WAIT_MS, "wasm root close");
		};
		view = {
			metricsSnapshot: () => server.metricsSnapshot(),
			tlsSnapshot: () => server.tlsSnapshot(),
			setUnknownSniPolicy: (policy) => server.setUnknownSniPolicy(policy),
			close: () => withTimeout(server.close(), WAIT_MS, "wasm root close"),
		};
	}
	try {
		return await scenario(open, view);
	} finally {
		for (const c of clients) c.close();
		await close();
	}
}

type RootServerView = {
	metricsSnapshot(): Record<string, unknown>;
	tlsSnapshot(): { sniServerNames: string[]; unknownSniPolicy: string };
	setUnknownSniPolicy(policy: "reject" | "default"): Promise<void>;
	close(): Promise<void>;
};

const CUMULATIVE_SERVER_COUNTERS = [
	"limitExceededCount",
	"rateLimitedCount",
	"defaultCertSelections",
	"sniCertSelections",
	"unknownSniRejectedCount",
	"datagramsDropped",
	"datagramsDroppedTooLarge",
	"datagramsDroppedTransportBuffer",
] as const;

/**
 * Under `maxSessions: 1`, `maxDatagramSize: 500` and a burst of two
 * handshakes: a session, a connect over the cap, a connect over the rate and
 * one oversize datagram, then `unknownSniPolicy` set to "default". The
 * cumulative server counters and the TLS snapshot before and after
 * `server.close()`.
 */
async function countersAcrossServerClose(
	open: () => Promise<ClientTransport>,
	server: RootServerView,
) {
	const first = await open();
	const refusals = [await outcome(() => open()), await outcome(() => open())];
	const writer = first.datagrams.writable.getWriter();
	await writer.write(new Uint8Array(900));
	writer.releaseLock();
	const counters = () => {
		const m = server.metricsSnapshot();
		return Object.fromEntries(CUMULATIVE_SERVER_COUNTERS.map((k) => [k, m[k]]));
	};
	const deadline = Date.now() + WAIT_MS;
	while (counters().datagramsDroppedTooLarge === 0 && Date.now() < deadline) {
		await sleep(20);
	}
	await server.setUnknownSniPolicy("default");
	const tls = () => {
		const { sniServerNames, unknownSniPolicy } = server.tlsSnapshot();
		return { sniServerNames, unknownSniPolicy };
	};
	const before = { counters: counters(), tls: tls() };
	await server.close();
	const m = server.metricsSnapshot();
	const gauges = Object.fromEntries(
		[
			"sessionsActive",
			"handshakesInFlight",
			"streamsActive",
			"queuedBytesGlobal",
		].map((k) => [k, m[k]]),
	);
	return {
		refusals: refusals.map((r) => ("error" in r ? r.error.code : "connected")),
		before,
		after: { counters: counters(), gauges, tls: await outcome(tls) },
	};
}

/**
 * A client whose first packet alone reaches a root server with
 * `handshakeTimeoutMs: 500`: the server's `handshakesInFlight` while it
 * waits, and its `limitExceededCount` once the deadline has passed.
 */
async function stalledHandshake(engine: Engine) {
	const limits = { handshakeTimeoutMs: 500 };
	let server: { metricsSnapshot(): Record<string, unknown> };
	let dial: () => Promise<unknown>;
	let close: () => Promise<void>;
	if (engine === "native") {
		const port = nextPort(10100, 1000);
		const native = createNativeRootServer({
			host: "127.0.0.1",
			port,
			tls: nativeTls,
			limits,
			onSession: () => {},
		});
		server = native;
		let forwarded = false;
		const back = await Bun.udpSocket({ socket: { data() {} } });
		const front = await Bun.udpSocket({
			hostname: "127.0.0.1",
			port: 0,
			socket: {
				data(_socket, data) {
					if (forwarded) return;
					forwarded = true;
					back.send(data, port, "127.0.0.1");
				},
			},
		});
		const client = new WebTransport(`https://127.0.0.1:${front.port}`, {
			tls: { insecureSkipVerify: true },
			limits,
		});
		dial = () => client.ready;
		close = async () => {
			client.close();
			front.close();
			back.close();
			await withTimeout(native.close(), WAIT_MS, "native root close");
		};
	} else {
		const wasm = wasmModule;
		if (!wasm) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
		const wasmServer = await createWasmRootServer({
			host: serverAddr.address,
			port: serverAddr.port,
			tls: { allowSelfSigned: true },
			limits,
			wasm,
			bind: async () => relay.endpoint(serverAddr),
			onSession: () => {},
		});
		server = wasmServer;
		const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
		const inner = relay.endpoint(addr);
		let forwarded = false;
		const firstOnly: UdpTransport = {
			send(data, dest) {
				if (forwarded) return;
				forwarded = true;
				inner.send(data, dest);
			},
			onPacket: (cb) => inner.onPacket(cb),
		};
		const managers: { close(): void }[] = [];
		dial = async () => {
			const { manager } = await connectWasm(
				wasm,
				firstOnly,
				"localhost",
				`${addr.address}:${addr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
				{ certHashBase64: wasmServer.certHashBase64, limits },
			);
			managers.push(manager);
		};
		close = async () => {
			for (const m of managers) m.close();
			await withTimeout(wasmServer.close(), WAIT_MS, "wasm root close");
		};
	}
	try {
		const dialed = outcome(() => withTimeout(dial(), WAIT_MS, "stalled dial"));
		const read = (key: string) => server.metricsSnapshot()[key];
		let deadline = Date.now() + WAIT_MS;
		while (read("handshakesInFlight") === 0 && Date.now() < deadline) {
			await sleep(10);
		}
		const inFlightWhileWaiting = read("handshakesInFlight");
		deadline = Date.now() + WAIT_MS;
		while (read("handshakesInFlight") !== 0 && Date.now() < deadline) {
			await sleep(20);
		}
		await dialed;
		return {
			inFlightWhileWaiting,
			inFlightAfter: read("handshakesInFlight"),
			limitExceededCount: read("limitExceededCount"),
		};
	} finally {
		await close();
	}
}

/** How a second connect fails, and whether the first session stays open. */
async function secondIsRefused(open: () => Promise<ClientTransport>) {
	const first = await open();
	const second = await outcome(() => open());
	return {
		second: "error" in second ? second.error.code : "connected",
		first: await settledWithin(first.closed, 200),
	};
}

/**
 * Under `maxSessions: 2`, with two sessions open, the first closes its
 * session (its client keeps the connection where the engine allows): a new
 * connect is refused, retried every 100 ms, until it gets in. Whether it got
 * in within 2 s.
 */
async function slotAfterSessionClose(open: () => Promise<ClientTransport>) {
	const first = await open();
	await open();
	first.close({ closeCode: 0 });
	await withTimeout(first.closed, WAIT_MS, "first closed");
	const deadline = Date.now() + 2000;
	while (Date.now() < deadline) {
		const next = await outcome(() => open());
		if ("ok" in next) return { readmittedWithin2s: true };
		await sleep(100);
	}
	return { readmittedWithin2s: false };
}

type StreamErrorShape = {
	code: string | null;
	source: unknown;
	streamErrorCode: unknown;
};

/**
 * How an operation on a stream ended, with the fields a caller branches on.
 * The message is free text and differs between engines, so it is left out.
 */
async function streamOutcome(
	operation: () => Promise<unknown>,
): Promise<{ ok: unknown } | { error: StreamErrorShape }> {
	try {
		const value = await operation();
		return { ok: value === undefined ? "undefined" : value };
	} catch (error) {
		const e = error as {
			code?: unknown;
			source?: unknown;
			streamErrorCode?: unknown;
		};
		return {
			error: {
				code: typeof e.code === "string" ? e.code : null,
				source: e.source ?? null,
				streamErrorCode: e.streamErrorCode ?? null,
			},
		};
	}
}

type Closer = "server" | "client";
type StreamOutcome = Awaited<ReturnType<typeof streamOutcome>>;
type SideOutcome = {
	read: StreamOutcome;
	write: StreamOutcome;
	writeAgain: StreamOutcome;
};
type SessionEndRun = Promise<{ server: SideOutcome; client: SideOutcome }>;

const sessionEndRuns = new Map<string, SessionEndRun>();

/**
 * One bidi stream open on both sides with a byte exchanged each way; then
 * `closer` closes the session. Reports a read pending across the close and a
 * write after it, on each side. Memoized: several cases read one run.
 */
function streamsAtSessionEnd(engine: Engine, closer: Closer): SessionEndRun {
	const key = `${engine}:${closer}`;
	const cached = sessionEndRuns.get(key);
	if (cached) return cached;
	const run = withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const clientStream = await client.createBidirectionalStream();
		const clientWriter = clientStream.writable.getWriter();
		await clientWriter.write(Uint8Array.of(1));
		const accepted = await readWithTimeout(
			session.incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const serverReader = accepted.value.readable.getReader();
		await readWithTimeout(serverReader, WAIT_MS, "server first read");
		const serverWriter = accepted.value.writable.getWriter();
		await serverWriter.write(Uint8Array.of(2));
		const clientReader = clientStream.readable.getReader();
		await readWithTimeout(clientReader, WAIT_MS, "client first read");

		const serverRead = streamOutcome(() =>
			readWithTimeout(serverReader, WAIT_MS, "server read"),
		);
		const clientRead = streamOutcome(() =>
			readWithTimeout(clientReader, WAIT_MS, "client read"),
		);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const write = (writer: WritableStreamDefaultWriter<Uint8Array>) =>
			streamOutcome(() =>
				withTimeout(writer.write(Uint8Array.of(3)), WAIT_MS, "write"),
			);
		return {
			server: {
				read: await serverRead,
				write: await write(serverWriter),
				writeAgain: await write(serverWriter),
			},
			client: {
				read: await clientRead,
				write: await write(clientWriter),
				writeAgain: await write(clientWriter),
			},
		};
	});
	sessionEndRuns.set(key, run);
	return run;
}

function sessionEndCases(): ParityCase[] {
	const out: ParityCase[] = [];
	for (const closer of ["server", "client"] as const) {
		for (const side of ["server", "client"] as const) {
			for (const op of ["read", "write", "writeAgain"] as const) {
				out.push({
					name: `${closer} closes the session: a ${op} on an open stream on the ${side} fails with E_SESSION_CLOSED`,
					expected: {
						error: {
							code: "E_SESSION_CLOSED",
							source: "session",
							streamErrorCode: null,
						},
					},
					async run(engine) {
						return (await streamsAtSessionEnd(engine, closer))[side][op];
					},
				});
			}
		}
	}
	return out;
}

type Side = "server" | "client";

/**
 * A bidi stream open on both sides with a byte exchanged each way, as seen
 * from `side`: its reader and writer, and the other side's.
 */
async function openStreamPair(rig: Rig, side: Side) {
	const client = await rig.open();
	const session = await rig.session();
	const clientStream = await client.createBidirectionalStream();
	const clientWriter = clientStream.writable.getWriter();
	await clientWriter.write(Uint8Array.of(1));
	const accepted = await readWithTimeout(
		session.incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (accepted.done) throw new Error("no incoming stream");
	const serverReader = accepted.value.readable.getReader();
	await readWithTimeout(serverReader, WAIT_MS, "server first read");
	const serverWriter = accepted.value.writable.getWriter();
	await serverWriter.write(Uint8Array.of(2));
	const clientReader = clientStream.readable.getReader();
	await readWithTimeout(clientReader, WAIT_MS, "client first read");
	const ends = {
		server: { reader: serverReader, writer: serverWriter },
		client: { reader: clientReader, writer: clientWriter },
	};
	return {
		local: ends[side],
		peer: ends[side === "server" ? "client" : "server"],
	};
}

function writeOutcome(writer: WritableStreamDefaultWriter<Uint8Array>) {
	return streamOutcome(() =>
		withTimeout(writer.write(Uint8Array.of(3)), WAIT_MS, "write"),
	);
}

/** Write until a write fails (bounded), then once more. */
async function writeUntilRefused(
	writer: WritableStreamDefaultWriter<Uint8Array>,
) {
	for (let i = 0; i < 100; i++) {
		const first = await writeOutcome(writer);
		if ("error" in first) return { first, again: await writeOutcome(writer) };
		await sleep(20);
	}
	return { first: "never refused", again: null };
}

/** The peer stops our sending half with code 41: how two writes end. */
async function writesAfterPeerStopSending(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.reader.cancel(41), WAIT_MS, "peer cancel");
		return writeUntilRefused(local.writer);
	});
}

/** The peer stops our sending half with code 41: our readable still delivers. */
async function readAfterPeerStopSending(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.reader.cancel(41), WAIT_MS, "peer cancel");
		const refused = (await writeUntilRefused(local.writer)).first;
		await peer.writer.write(Uint8Array.of(5));
		return { refused, read: await readBytes(local.reader, 1) };
	});
}

/** The peer resets its sending half with code 42: our read, then two writes. */
async function writesAfterPeerReset(engine: Engine, side: Side) {
	return withRig(engine, {}, async (rig) => {
		const { local, peer } = await openStreamPair(rig, side);
		await withTimeout(peer.writer.abort(42), WAIT_MS, "peer abort");
		const read = await streamOutcome(() =>
			readWithTimeout(local.reader, WAIT_MS, "read after reset"),
		);
		return {
			read,
			write: await writeOutcome(local.writer),
			writeAgain: await writeOutcome(local.writer),
		};
	});
}

function peerStreamControlCases(): ParityCase[] {
	const out: ParityCase[] = [];
	for (const side of ["server", "client"] as const) {
		out.push(
			{
				name: `the peer stops sending with code 41: the ${side}'s write fails with E_STOP_SENDING 41, and so does the next`,
				expected: {
					first: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
					again: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
				},
				run: (engine) => writesAfterPeerStopSending(engine, side),
			},
			{
				name: `the peer stops sending with code 41: the ${side}'s readable still delivers after the refused write`,
				expected: {
					refused: {
						error: {
							code: "E_STOP_SENDING",
							source: "stream",
							streamErrorCode: 41,
						},
					},
					read: [5],
				},
				run: (engine) => readAfterPeerStopSending(engine, side),
			},
			{
				name: `the peer resets with code 42: the ${side}'s read fails with E_STREAM_RESET 42 and its writable stays usable`,
				expected: {
					read: {
						error: {
							code: "E_STREAM_RESET",
							source: "stream",
							streamErrorCode: 42,
						},
					},
					write: { ok: "undefined" },
					writeAgain: { ok: "undefined" },
				},
				run: (engine) => writesAfterPeerReset(engine, side),
			},
		);
	}
	return out;
}

/**
 * The server's two bidi slots are taken by streams it opened itself, so the
 * client's stream is over the cap: report how the client's writes end.
 */
async function overCapPeerStream(engine: Engine) {
	return withRig(
		engine,
		{ limits: { maxStreamsPerSessionBidi: 2 } },
		async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			await session.createBidirectionalStream();
			await session.createBidirectionalStream();
			const stream = await client.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			return streamOutcome(async () => {
				for (let i = 0; i < 100; i++) {
					await withTimeout(writer.write(Uint8Array.of(i)), WAIT_MS, "write");
					await sleep(20);
				}
				return "never refused";
			});
		},
	);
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

/** Pending `read()` on an incoming-streams readable, settled within the bound. */
function readOutcome(stream: ReadableStream<unknown>): Promise<Outcome> {
	const reader = stream.getReader();
	return outcome(async () => {
		const { done } = await readWithTimeout(reader, WAIT_MS, "read");
		return { done };
	});
}

/**
 * Let a session idle out: open through a path that is then cut, so neither
 * end hears from the other until the 1 s idle timer fires on both.
 */
async function idleOut(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { client, cut } = await rig.openCuttable();
		const session = await rig.session();
		const serverIncoming = readOutcome(session.incomingBidirectionalStreams);
		const clientIncoming = readOutcome(client.incomingBidirectionalStreams);
		cut();
		return {
			server: {
				closed: await outcome(() =>
					withTimeout(session.closed, WAIT_MS, "server closed"),
				),
				incoming: await serverIncoming,
			},
			client: {
				closed: await outcome(() =>
					withTimeout(client.closed, WAIT_MS, "client closed"),
				),
				incoming: await clientIncoming,
			},
		};
	});
}

/**
 * A stream the server opened, seen by a client that accepted it: the server
 * already wrote one byte and the client read it.
 */
async function serverCreatedPair(rig: Rig) {
	const client = await rig.open();
	const session = await rig.session();
	const stream = await session.createBidirectionalStream();
	const serverWriter = stream.writable.getWriter();
	await serverWriter.write(Uint8Array.of(1));
	const accepted = await readWithTimeout(
		client.incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"client accept",
	);
	if (accepted.done) throw new Error("no incoming stream");
	const clientReader = accepted.value.readable.getReader();
	await readWithTimeout(clientReader, WAIT_MS, "client first read");
	return {
		client,
		session,
		server: { reader: stream.readable.getReader(), writer: serverWriter },
		peer: { reader: clientReader, writer: accepted.value.writable.getWriter() },
	};
}

/** Read from `reader` until `count` bytes arrived (bounded). */
async function readBytes(
	reader: Parameters<typeof readWithTimeout<Uint8Array>>[0],
	count: number,
) {
	const bytes: number[] = [];
	while (bytes.length < count) {
		const { done, value } = await readWithTimeout(
			reader,
			WAIT_MS,
			"read bytes",
		);
		if (done) break;
		bytes.push(...value);
	}
	return bytes;
}

const STREAM_CODE_REASONS: [string, (code: number) => unknown][] = [
	["number", (code) => code],
	["{ streamErrorCode }", (code) => ({ streamErrorCode: code })],
	[
		"WebTransportError",
		(code) =>
			new WebTransportError("E_STREAM_RESET", "app", { streamErrorCode: code }),
	],
];

/** How a server-created stream's abort and cancel reach the client. */
async function createdStreamCodes(engine: Engine) {
	const out: Record<string, unknown> = {};
	for (const [label, reason] of STREAM_CODE_REASONS) {
		out[`bidi abort(${label})`] = await withRig(engine, {}, async (rig) => {
			const { server, peer } = await serverCreatedPair(rig);
			await withTimeout(server.writer.abort(reason(77)), WAIT_MS, "abort");
			return streamOutcome(() =>
				readWithTimeout(peer.reader, WAIT_MS, "client read"),
			);
		});
		out[`bidi cancel(${label})`] = await withRig(engine, {}, async (rig) => {
			const { server, peer } = await serverCreatedPair(rig);
			await withTimeout(server.reader.cancel(reason(78)), WAIT_MS, "cancel");
			return (await writeUntilRefused(peer.writer)).first;
		});
		out[`uni abort(${label})`] = await withRig(engine, {}, async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			const writable = await session.createUnidirectionalStream();
			const writer = writable.getWriter();
			await writer.write(Uint8Array.of(1));
			const accepted = await readWithTimeout(
				client.incomingUnidirectionalStreams.getReader(),
				WAIT_MS,
				"client accept uni",
			);
			if (accepted.done) throw new Error("no incoming stream");
			const reader = accepted.value.getReader();
			await readWithTimeout(reader, WAIT_MS, "client first read");
			await withTimeout(writer.abort(reason(77)), WAIT_MS, "abort");
			return streamOutcome(() =>
				readWithTimeout(reader, WAIT_MS, "client read"),
			);
		});
	}
	return out;
}

function chunkOutcome(write: () => Promise<unknown>) {
	return outcome(write).then((o) =>
		"error" in o ? { error: { ...o.error, message: undefined } } : o,
	);
}

/** Which chunk types a server-created stream's writable takes. */
async function createdStreamChunkTypes(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		const arrayBuffer = await chunkOutcome(() =>
			server.writer.write(Uint8Array.of(2).buffer as unknown as Uint8Array),
		);
		const typedArray = await chunkOutcome(() =>
			server.writer.write(new Uint16Array([0x0403]) as unknown as Uint8Array),
		);
		const received = await readBytes(peer.reader, 3);
		let errorName: string | null = null;
		const string = await outcome(async () => {
			try {
				await server.writer.write("text" as unknown as Uint8Array);
			} catch (error) {
				errorName = (error as Error).name;
				throw error;
			}
		});
		return {
			arrayBuffer,
			typedArray,
			received,
			string: "error" in string ? { errorName } : string,
		};
	});
}

/**
 * A refused chunk sends nothing: the peer sees no reset, and the readable
 * still delivers.
 */
async function createdStreamAfterRefusedChunk(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		let refused: string | null = null;
		await server.writer.write("text" as unknown as Uint8Array).catch((e) => {
			refused = (e as Error).name;
		});
		const peerRead = await readWithTimeout(peer.reader, 300, "peer read").then(
			() => "settled",
			(e: Error) =>
				e.message.startsWith("timeout after") ? "pending" : "settled",
		);
		await peer.writer.write(Uint8Array.of(4));
		return { refused, peerRead, read: await readBytes(server.reader, 1) };
	});
}

/** Each half of a server-created bidi stream outlives the other's teardown. */
async function createdStreamHalves(
	engine: Engine,
	ended: "readable" | "writable",
) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		if (ended === "readable") {
			await withTimeout(server.reader.cancel(78), WAIT_MS, "cancel");
			const write = await writeOutcome(server.writer);
			return { write, peerRead: await readBytes(peer.reader, 1) };
		}
		await withTimeout(server.writer.abort(77), WAIT_MS, "abort");
		const peerWrite = await writeOutcome(peer.writer);
		const read = await streamOutcome(async () => {
			const { value } = await readWithTimeout(server.reader, WAIT_MS, "read");
			return Array.from(value ?? []);
		});
		return { peerWrite, read };
	});
}

/** A created bidi stream completes both ways without the peer closing first. */
async function createdStreamClose(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const { server, peer } = await serverCreatedPair(rig);
		const close = await settledWithin(server.writer.close(), 2000);
		const peerEnd = await readWithTimeout(peer.reader, WAIT_MS, "peer end");
		await peer.writer.write(Uint8Array.of(5));
		const read = await readWithTimeout(server.reader, WAIT_MS, "server read");
		return {
			close,
			peerDone: peerEnd.done,
			read: Array.from(read.value ?? []),
		};
	});
}

/**
 * Under a one-stream cap, a second open with `waitUntilAvailable` waits for
 * the first stream to finish both ways, then opens.
 */
async function createdStreamWaitsForSlot(engine: Engine) {
	return withRig(
		engine,
		{ limits: { maxStreamsPerSessionBidi: 1 } },
		async (rig) => {
			const { session, server, peer } = await serverCreatedPair(rig);
			const second = session.createBidirectionalStream({
				waitUntilAvailable: true,
			});
			second.catch(() => {});
			const whileOpen = await settledWithin(second, 300);
			await server.writer.close();
			await readWithTimeout(peer.reader, WAIT_MS, "peer end");
			await peer.writer.close();
			await readWithTimeout(server.reader, WAIT_MS, "server end");
			return {
				whileOpen,
				afterRelease: await outcome(async () => {
					const stream = await withTimeout(second, WAIT_MS, "second open");
					return stream.writable instanceof WritableStream;
				}),
			};
		},
	);
}

/** Server-created streams once their session is closed by `closer`. */
async function createdStreamsAtSessionEnd(engine: Engine, closer: Closer) {
	return withRig(engine, {}, async (rig) => {
		const { client, session, server } = await serverCreatedPair(rig);
		const uni = (await session.createUnidirectionalStream()).getWriter();
		await uni.write(Uint8Array.of(1));
		const pendingRead = streamOutcome(() =>
			readWithTimeout(server.reader, WAIT_MS, "server read"),
		);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		return {
			read: await pendingRead,
			write: await writeOutcome(server.writer),
			uniWrite: await writeOutcome(uni),
		};
	});
}

const SESSION_CLOSED = {
	error: { code: "E_SESSION_CLOSED", source: "session", streamErrorCode: null },
};

/**
 * Client-created streams, one the server accepted and one it never did, bidi
 * and uni, with no read pending when `closer` closes the session; 150 ms
 * after both ends report closed, each is written twice, closed and (bidi)
 * read.
 */
async function idleClientStreamsAtSessionEnd(engine: Engine, closer: Closer) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const open = async (kind: "bidi" | "uni") => {
			if (kind === "uni") {
				const writer = (await client.createUnidirectionalStream()).getWriter();
				await writer.write(Uint8Array.of(1));
				return { writer, readable: null };
			}
			const stream = await client.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			await writer.write(Uint8Array.of(1));
			return { writer, readable: stream.readable };
		};
		const acceptedBidi = await open("bidi");
		const bidi = await readWithTimeout(
			session.incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept bidi",
		);
		if (bidi.done) throw new Error("no incoming bidi stream");
		await readWithTimeout(bidi.value.readable.getReader(), WAIT_MS, "read 1");
		const acceptedUni = await open("uni");
		const uni = await readWithTimeout(
			session.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"accept uni",
		);
		if (uni.done) throw new Error("no incoming uni stream");
		await readWithTimeout(uni.value.getReader(), WAIT_MS, "read 1");
		const unacceptedBidi = await open("bidi");
		const unacceptedUni = await open("uni");
		const closedFirstBidi = await open("bidi");
		const closedFirstUni = await open("uni");
		await sleep(50);
		if (closer === "server") session.close({ code: 7 });
		else client.close({ closeCode: 7 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		await sleep(150);
		const read = async (end: Awaited<ReturnType<typeof open>>) =>
			end.readable
				? {
						read: await streamOutcome(() =>
							readWithTimeout(end.readable.getReader(), WAIT_MS, "read"),
						),
					}
				: {};
		const close = (end: Awaited<ReturnType<typeof open>>) =>
			streamOutcome(() => withTimeout(end.writer.close(), WAIT_MS, "close"));
		const after = async (end: Awaited<ReturnType<typeof open>>) => ({
			write: await writeOutcome(end.writer),
			writeAgain: await writeOutcome(end.writer),
			...(await read(end)),
		});
		const closedFirst = async (end: Awaited<ReturnType<typeof open>>) => ({
			close: await close(end),
			write: await writeOutcome(end.writer),
			...(await read(end)),
		});
		return {
			acceptedBidi: await after(acceptedBidi),
			acceptedUni: await after(acceptedUni),
			unacceptedBidi: await after(unacceptedBidi),
			unacceptedUni: await after(unacceptedUni),
			closedFirstBidi: await closedFirst(closedFirstBidi),
			closedFirstUni: await closedFirst(closedFirstUni),
		};
	});
}

/**
 * `sender` writes 5000 bytes on a stream it opened (with a FIN when `fin`),
 * waits until the peer has accepted the stream and the bytes have had time to
 * arrive, then closes the session. The peer starts reading only after both
 * ends report closed: what it reads, and how its reading ends.
 */
async function unreadBytesAtSessionEnd(
	engine: Engine,
	sender: Side,
	kind: "bidi" | "uni",
	fin: boolean,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const open = async () => {
			if (kind === "uni") return from.createUnidirectionalStream();
			return (await from.createBidirectionalStream()).writable;
		};
		const writer = (await open()).getWriter();
		await writer.write(new Uint8Array(5000).fill(9));
		if (fin) await withTimeout(writer.close(), WAIT_MS, "sender close");
		const incoming =
			kind === "uni"
				? to.incomingUnidirectionalStreams
				: to.incomingBidirectionalStreams;
		const accepted = await readWithTimeout(
			(incoming as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const readable = (
			kind === "uni"
				? accepted.value
				: (accepted.value as { readable: ReadableStream<Uint8Array> }).readable
		) as ReadableStream<Uint8Array>;
		await sleep(200);
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const reader = readable.getReader();
		let bytes = 0;
		const end = await streamOutcome(async () => {
			for (;;) {
				const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
				if (done) return "FIN";
				bytes += value.byteLength;
			}
		});
		return { bytes, end };
	});
}

/**
 * `sender` writes 100 bytes on a uni stream; the peer reads them, and only
 * then does the sender close the stream (FIN) and, once that had time to
 * arrive, the session. What the peer's next read sees: the readable reads one
 * chunk ahead of a reader that took everything, so the FIN reached it before
 * the session ended.
 */
async function finAfterLastReadAtSessionEnd(engine: Engine, sender: Side) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(new Uint8Array(100).fill(4));
		const accepted = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const reader = (accepted.value as ReadableStream<Uint8Array>).getReader();
		const first = await readWithTimeout(reader, WAIT_MS, "first read");
		await withTimeout(writer.close(), WAIT_MS, "sender close");
		await sleep(200);
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		const end = await streamOutcome(async () => {
			const { done } = await readWithTimeout(reader, WAIT_MS, "read");
			return done ? "FIN" : "data";
		});
		return { first: first.value?.byteLength, end };
	});
}

const WAITED_BYTES = 256 * 1024;

/**
 * The peer reads a `kind` stream the `sender` opened, a read always waiting,
 * while the sender writes 256 KiB, finishes the stream (`fin`, awaiting its
 * acknowledgement) or not, and closes the session at once. What the reader
 * got and how its reading ended.
 */
async function waitingReaderAtSessionEnd(
	engine: Engine,
	sender: Side,
	kind: "bidi" | "uni",
	fin: boolean,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const writable =
			kind === "uni"
				? await from.createUnidirectionalStream()
				: (await from.createBidirectionalStream()).writable;
		const writer = writable.getWriter();
		await writer.write(Uint8Array.of(1));
		const incoming =
			kind === "uni"
				? to.incomingUnidirectionalStreams
				: to.incomingBidirectionalStreams;
		const accepted = await readWithTimeout(
			(incoming as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const readable = (
			kind === "uni"
				? accepted.value
				: (accepted.value as { readable: ReadableStream<Uint8Array> }).readable
		) as ReadableStream<Uint8Array>;
		const reader = readable.getReader();
		let bytes = 0;
		const end = streamOutcome(async () => {
			for (;;) {
				const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
				if (done) return "FIN";
				bytes += value.byteLength;
			}
		});
		await writer.write(new Uint8Array(WAITED_BYTES - 1).fill(6));
		if (fin) await withTimeout(writer.close(), WAIT_MS, "sender close");
		if (sender === "server") session.close({ code: 3 });
		else client.close({ closeCode: 3 });
		const ended = await end;
		await withTimeout(session.closed, WAIT_MS, "server closed");
		await withTimeout(client.closed, WAIT_MS, "client closed");
		return fin ? { bytes, end: ended } : { end: ended };
	});
}

/**
 * A server with `maxDatagramSize: 500` and a client that allows 1200: the
 * client sends 500-, 501- and 900-byte datagrams. What the server delivers
 * and counts as dropped.
 */
async function inboundOversizeDatagrams(engine: Engine) {
	const rig = await startBudgetRig(engine, { maxDatagramSize: 500 });
	try {
		const incoming = rig.session.incomingDatagrams()[Symbol.asyncIterator]();
		const writer = rig.client.datagrams.writable.getWriter();
		const delivered: number[] = [];
		for (const size of [500, 501, 900]) {
			await writer.write(new Uint8Array(size));
		}
		for (;;) {
			const next = await nextWithTimeout(incoming, 400, "datagram").catch(
				() => null,
			);
			if (!next || next.done) break;
			delivered.push(next.value.byteLength);
		}
		return { delivered, drops: rig.drops() };
	} finally {
		await rig.close();
	}
}

type ByobReader = {
	read(view: Uint8Array): Promise<{ done: boolean; value?: Uint8Array }>;
	cancel(reason?: unknown): Promise<void>;
};

/** One BYOB read into a fresh `size`-byte view: its bytes, or "done". */
async function byobRead(reader: ByobReader, size: number) {
	const r = await readWithTimeout(
		reader as unknown as Parameters<
			typeof readWithTimeout<Uint8Array, [Uint8Array]>
		>[0],
		WAIT_MS,
		"byob read",
		new Uint8Array(size),
	);
	return r.done ? "done" : Array.from(r.value ?? []);
}

/**
 * BYOB reads on a stream `sender` opened (bidi from the server, uni from the
 * client): an exact-size read, a short read of what is buffered, reads across
 * a later chunk to the FIN; then on a second stream a BYOB reader's cancel
 * with code 41, read back from the sender's next write.
 */
async function byobReads(engine: Engine, sender: Side) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			sender === "server" ? [session, client] : [client, session];
		const open = async () => {
			if (sender === "server") {
				return (await from.createBidirectionalStream()).writable.getWriter();
			}
			return (await from.createUnidirectionalStream()).getWriter();
		};
		const incoming = (
			sender === "server"
				? to.incomingBidirectionalStreams
				: to.incomingUnidirectionalStreams
		) as ReadableStream<unknown>;
		const accepts = incoming.getReader();
		const accept = async () => {
			const next = await readWithTimeout(accepts, WAIT_MS, "accept");
			if (next.done) throw new Error("no incoming stream");
			const readable = (
				sender === "server"
					? (next.value as { readable: ReadableStream<Uint8Array> }).readable
					: next.value
			) as ReadableStream<Uint8Array>;
			return (
				readable as unknown as {
					getReader(o: { mode: "byob" }): ByobReader;
				}
			).getReader({ mode: "byob" });
		};
		const bytes = (from: number, to: number) =>
			Uint8Array.from({ length: to - from + 1 }, (_, i) => from + i);

		const writer = await open();
		await writer.write(bytes(1, 10));
		const reader = await accept();
		const exact = await byobRead(reader, 4);
		await sleep(50);
		const short = await byobRead(reader, 100);
		await writer.write(bytes(11, 20));
		await writer.close();
		const across: unknown[] = [];
		for (let i = 0; i < 4; i++) {
			const r = await byobRead(reader, 8);
			across.push(r);
			if (r === "done") break;
		}

		const stopped = await open();
		await stopped.write(Uint8Array.of(1));
		const cancelled = await accept();
		await withTimeout(cancelled.cancel(41), WAIT_MS, "byob cancel");
		const afterCancel = await (async () => {
			for (let i = 0; i < 100; i++) {
				const w = await streamOutcome(() =>
					withTimeout(stopped.write(Uint8Array.of(2)), WAIT_MS, "write"),
				);
				if ("error" in w) return w;
				await sleep(20);
			}
			return "never refused";
		})();
		return { exact, short, across, afterCancel };
	});
}

type LogScenario =
	| "a local close"
	| "a local stream-cap refusal"
	| "an idle timeout"
	| "a server shutdown"
	| "a refusal at the server's maxSessions"
	| "an untrusted certificate";

const LOG_SCENARIOS: readonly LogScenario[] = [
	"a local close",
	"a local stream-cap refusal",
	"an idle timeout",
	"a server shutdown",
	"a refusal at the server's maxSessions",
	"an untrusted certificate",
];

const warn = (msg: string) => ({ level: "warn", msg });
const LOG_EXPECTED: Record<LogScenario, unknown> = {
	"a local close": { connect: null, events: [] },
	"a local stream-cap refusal": {
		connect: null,
		events: [
			warn("limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)"),
		],
	},
	"an idle timeout": {
		connect: null,
		events: [
			{
				level: "info",
				msg: "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)",
			},
		],
	},
	"a server shutdown": {
		connect: null,
		events: [
			{
				level: "info",
				msg: "session closed: the server is shutting down (E_SERVER_CLOSING)",
			},
		],
	},
	"a refusal at the server's maxSessions": {
		connect: "E_LIMIT_EXCEEDED",
		events: [warn("connect failed: E_LIMIT_EXCEEDED")],
	},
	"an untrusted certificate": {
		connect: "E_TLS",
		events: [warn("connect failed: E_TLS")],
	},
};

/**
 * A root server of `engine` with `limits.maxSessions: 1` holding one session:
 * a second root client with `log` is refused. The `/portable` server takes no
 * session cap, so this builds the root servers directly.
 */
async function refusedAtMaxSessions(engine: Engine) {
	const events: { level: string; msg: string }[] = [];
	const log = (e: { level: string; msg: string }) => {
		if (!e.msg.includes("insecureSkipVerify"))
			events.push({ level: e.level, msg: e.msg });
	};
	const cleanup: (() => unknown)[] = [];
	try {
		let connectWith: (withLog: boolean) => Promise<{ close(): void }>;
		const limits = { maxSessions: 1 };
		if (engine === "native") {
			const server = createNativeRootServer({
				host: "127.0.0.1",
				port: 0,
				tls: nativeTls,
				limits,
				onSession: () => {},
			});
			cleanup.push(() => server.close());
			connectWith = (withLog) =>
				connectNative(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
					...(withLog ? { log } : {}),
				});
		} else {
			if (!wasmModule) throw new Error("wasm pkg unavailable");
			const wasm = wasmModule;
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
			const server = await createWasmRootServer({
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				limits,
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: () => {},
			});
			cleanup.push(() => server.close());
			connectWith = async (withLog) => {
				const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
				const { session, manager } = await connectWasm(
					wasm,
					relay.endpoint(addr),
					"localhost",
					`${addr.address}:${addr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{
						certHashBase64: server.certHashBase64,
						...(withLog ? { log } : {}),
					},
				);
				cleanup.unshift(() => manager.close());
				return session;
			};
		}
		const first = await withTimeout(connectWith(false), WAIT_MS, "first");
		cleanup.unshift(() => first.close());
		const second = await outcome(() =>
			withTimeout(connectWith(true), WAIT_MS, "second"),
		);
		await sleep(150);
		return {
			connect: "error" in second ? second.error.code : "connected",
			events,
		};
	} finally {
		for (const fn of cleanup) {
			await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup").catch(
				() => {},
			);
		}
	}
}

/**
 * The `{ level, msg }` sequence a root client's `log` gets in `scenario`,
 * with `debug` off, and how its connect ended when that is the point.
 */
async function clientLogSequence(engine: Engine, scenario: LogScenario) {
	if (scenario === "a refusal at the server's maxSessions") {
		return refusedAtMaxSessions(engine);
	}
	return withRig(engine, {}, async (rig) => {
		const events: { level: string; msg: string }[] = [];
		const log = (e: { level: string; msg: string }) => {
			if (!e.msg.includes("insecureSkipVerify"))
				events.push({ level: e.level, msg: e.msg });
		};
		let connected: Outcome | null = null;
		const held: unknown[] = [];
		switch (scenario) {
			case "a local close": {
				const session = await rig.openRoot({ log });
				await session.createBidirectionalStream();
				session.close();
				break;
			}
			case "a local stream-cap refusal": {
				const session = await rig.openRoot({
					log,
					limits: { maxStreamsPerSessionUni: 1 },
				});
				// Held to the end: native would log a dropped stream the
				// garbage collector releases.
				held.push(await session.createUnidirectionalStream());
				for (let i = 0; i < 5; i++) {
					await outcome(() => session.createUnidirectionalStream());
				}
				break;
			}
			case "an idle timeout": {
				// Wasm has no keep-alive; native's must be off to idle out.
				let cut = () => {};
				const session = await rig.openRoot({
					log,
					onCut: (fn) => {
						cut = fn;
					},
					limits:
						engine === "native"
							? { ...IDLE_LIMITS, keepAliveIntervalMs: 0 }
							: IDLE_LIMITS,
				});
				cut();
				await outcome(() =>
					withTimeout(
						(session as unknown as { closed: Promise<unknown> }).closed,
						WAIT_MS,
						"idle close",
					),
				);
				break;
			}
			case "a server shutdown": {
				await rig.openRoot({ log });
				await rig.session();
				await withTimeout(rig.server.close(), WAIT_MS, "server close");
				break;
			}
			case "an untrusted certificate":
				connected = await outcome(() => rig.openRoot({ log, untrusted: true }));
				break;
		}
		// Past native's 10 ms batch window: a repeat would have arrived.
		await sleep(150);
		held.length = 0;
		return {
			connect:
				connected === null
					? null
					: "error" in connected
						? connected.error.code
						: "connected",
			events,
		};
	});
}

type WriteRole =
	| "root server"
	| "portable server"
	| "W3C client"
	| "root client";

/** One write on whatever shape a role's open hands back. */
async function writeOnce(stream: unknown): Promise<void> {
	const data = Uint8Array.of(1);
	const s = stream as Record<string, unknown>;
	if (typeof s.writeAll === "function") {
		await (s.writeAll as (d: Uint8Array) => Promise<void>).call(stream, data);
		return;
	}
	if (typeof s.write === "function" && "writableLength" in s) {
		await new Promise<void>((resolve, reject) =>
			(s.write as (d: Uint8Array, cb: (e?: Error | null) => void) => void).call(
				stream,
				data,
				(e) => (e ? reject(e) : resolve()),
			),
		);
		return;
	}
	const writable = (
		s.writable instanceof WritableStream ? s.writable : stream
	) as WritableStream<Uint8Array>;
	const writer = writable.getWriter();
	try {
		await writer.write(data);
	} finally {
		writer.releaseLock();
	}
}

/**
 * A stream of `kind` the role opened takes a write, then `close()` is called
 * (not awaited) and the next write is made at once: it fails with
 * E_SESSION_CLOSED on every role. Until 1.0.0 the native root sessions ended
 * their Node streams only when `closed` settled, so that write succeeded.
 */
async function writeRightAfterClose(engine: Engine, role: WriteRole) {
	return withRig(engine, {}, async (rig) => {
		let opener: StreamOpener;
		if (role === "W3C client") {
			opener = (await rig.open()) as unknown as StreamOpener;
		} else if (role === "root client") {
			opener = await rig.openRoot();
		} else if (role === "root server") {
			const pair = await rootPair(engine, {}, {});
			try {
				const accepted = await acceptedBidi(pair.client, pair.session);
				return await writeCodesAfterClose(pair.session, accepted);
			} finally {
				await pair.close();
			}
		} else {
			const client = await rig.open();
			opener = (await rig.session()) as unknown as StreamOpener;
			return writeCodesAfterClose(opener, await acceptedBidi(client, opener));
		}
		return writeCodesAfterClose(opener);
	});
}

/** A bidi stream `client` opened and wrote to, as the server accepted it. */
async function acceptedBidi(client: ClientTransport, server: unknown) {
	const stream = await client.createBidirectionalStream();
	await writeOnce(stream);
	const next = await readWithTimeout(
		(
			server as { incomingBidirectionalStreams: ReadableStream<unknown> }
		).incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (next.done) throw new Error("no incoming stream");
	return next.value;
}

async function writeCodesAfterClose(opener: StreamOpener, accepted?: unknown) {
	const streams: Record<string, unknown> = {
		bidi: await opener.createBidirectionalStream(),
		uni: await opener.createUnidirectionalStream(),
	};
	if (accepted !== undefined) streams.accepted = accepted;
	const before: Record<string, Outcome> = {};
	for (const [kind, stream] of Object.entries(streams)) {
		before[kind] = await outcome(() => writeOnce(stream));
	}
	opener.close();
	const after: Record<string, string | null> = {};
	for (const [kind, stream] of Object.entries(streams)) {
		const r = await outcome(() =>
			withTimeout(writeOnce(stream), WAIT_MS, "write after close"),
		);
		after[kind] = "error" in r ? r.error.code : "resolved";
	}
	return { before, after };
}

/**
 * The server writes on a bidi stream it accepted with a writer taken before
 * `close()`, in the same tick as the close: the write fails with
 * E_SESSION_CLOSED, and the client's pending read fails with
 * E_SESSION_CLOSED, never E_STREAM_RESET. Until 1.0.0 a native server
 * ended accepted W3C streams a microtask after close(), so that write
 * resolved and its bytes reached the peer.
 */
async function acceptedWriteInCloseTick(
	engine: Engine,
	role: "root server" | "portable server",
) {
	const run = async (client: ClientTransport, session: StreamOpener) => {
		const stream = await client.createBidirectionalStream();
		await writeOnce(stream);
		const accepted = await readWithTimeout(
			(
				session as unknown as {
					incomingBidirectionalStreams: ReadableStream<unknown>;
				}
			).incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept",
		);
		if (accepted.done) throw new Error("no incoming stream");
		const writer = (
			accepted.value as { writable: WritableStream<Uint8Array> }
		).writable.getWriter();
		const clientRead = outcome(() =>
			readWithTimeout(stream.readable.getReader(), WAIT_MS, "client read"),
		);
		session.close();
		const write = await outcome(() =>
			withTimeout(writer.write(Uint8Array.of(9)), WAIT_MS, "write in tick"),
		);
		const read = await clientRead;
		return {
			write: "error" in write ? write.error.code : "resolved",
			clientRead: "error" in read ? read.error.code : read.ok,
		};
	};
	if (role === "root server") {
		const pair = await rootPair(engine, {}, {});
		try {
			return await run(pair.client, pair.session);
		} finally {
			await pair.close();
		}
	}
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		return run(client, (await rig.session()) as unknown as StreamOpener);
	});
}

/**
 * The peer writes a chunk, `reader` reads it, the peer writes a second chunk
 * the readable reads ahead into its queue, then `closer` closes the session:
 * the queued chunk is discarded and the next read fails with
 * E_SESSION_CLOSED (docs/SPEC.md, "Read-ahead").
 */
async function readAheadDiscardedAtSessionEnd(
	engine: Engine,
	reader: Side,
	closer: "reader" | "writer",
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(new Uint8Array(1000).fill(1));
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const r = (next.value as ReadableStream<Uint8Array>).getReader();
		const reads: unknown[] = [
			(await readWithTimeout(r, WAIT_MS, "first read")).value?.length,
		];
		await writer.write(new Uint8Array(1000).fill(2));
		// No event says the readable has read the second chunk ahead: give the
		// chunk time to cross the loopback.
		await sleep(300);
		const closing = closer === "reader" ? to : from;
		(closing as { close(info?: unknown): void }).close();
		await withTimeout(
			(to as { closed: Promise<unknown> }).closed.catch(() => {}),
			WAIT_MS,
			"reader's session closed",
		);
		const after = await outcome(() =>
			readWithTimeout(r, WAIT_MS, "read after end"),
		);
		reads.push(
			"error" in after
				? after.error.code
				: (after.ok as { value?: Uint8Array }).value?.length,
		);
		return reads;
	});
}

/**
 * A client reads one chunk with a waiting read, then the server writes a
 * second the readable reads ahead into its queue: that chunk is charged to
 * the client's stream budget and shows in its session's `queuedBytes`
 * (docs/METRICS.md).
 */
async function clientReadAheadCharged(engine: Engine) {
	const pair = await idlePair(engine, {}, {});
	try {
		const { reader } = await openWritten(pair.client, 1);
		const server = await acceptNext(pair.incoming);
		const writer = server.writable.getWriter();
		const waiting = readWithTimeout(reader, WAIT_MS, "first read");
		await withTimeout(
			writer.write(new Uint8Array(1000).fill(1)),
			WAIT_MS,
			"first write",
		);
		const first = (await waiting).value?.length;
		await withTimeout(
			writer.write(new Uint8Array(1000).fill(2)),
			WAIT_MS,
			"second write",
		);
		const queued = () =>
			(pair.raw.metricsSnapshot() as { queuedBytes: number }).queuedBytes;
		const deadline = performance.now() + 2000;
		while (queued() < 1000 && performance.now() < deadline) await sleep(10);
		return { first, readAhead: queued() >= 1000 ? "charged" : "not charged" };
	} finally {
		await pair.close();
	}
}

/**
 * `count` reads issued at once on a uni stream `reader` accepted, then one
 * single-byte chunk written per read, each only after the previous read
 * settled: every read gets its own chunk, in order. Bun pulls a byte stream
 * once for several waiting reads, so a source that enqueues only from pull
 * served the first read and parked every later chunk.
 */
async function concurrentReads(
	engine: Engine,
	reader: Side,
	mode: "default" | "byob",
	count: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		await writer.write(Uint8Array.of(0));
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const readable = next.value as ReadableStream<Uint8Array>;
		const read: () => Promise<{ done: boolean; value?: Uint8Array }> =
			mode === "byob"
				? (() => {
						const r = (
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" });
						return () =>
							readWithTimeout(
								r as unknown as Parameters<
									typeof readWithTimeout<Uint8Array, [Uint8Array]>
								>[0],
								WAIT_MS,
								"byob read",
								new Uint8Array(8),
							);
					})()
				: (() => {
						const r = readable.getReader();
						return () => readWithTimeout(r, WAIT_MS, "read");
					})();
		const first = await withTimeout(read(), WAIT_MS, "first read");
		const reads = Array.from({ length: count }, () => read());
		const results: unknown[] = [Array.from(first.value ?? [])];
		for (let i = 0; i < count; i++) {
			await writer.write(Uint8Array.of(i + 1));
			results.push(
				await outcome(async () => {
					const r = await withTimeout(
						reads[i] as Promise<{ value?: Uint8Array }>,
						2000,
						`read ${i + 1}`,
					);
					return Array.from(r.value ?? []);
				}),
			);
		}
		return results;
	});
}

/**
 * The peer writes `size` bytes on a uni stream in 64 KiB chunks while
 * `reader` pauses after every chunk it reads, so data arrives while no read
 * waits and resuming the stream hands over data the transport buffered:
 * every byte arrives, then FIN, and every write resolves.
 */
async function slowReaderGetsEverything(
	engine: Engine,
	reader: Side,
	size: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const [from, to] =
			reader === "server" ? [client, session] : [session, client];
		const writer = (await from.createUnidirectionalStream()).getWriter();
		const chunk = new Uint8Array(64 * 1024).fill(7);
		const written = outcome(async () => {
			for (let sent = 0; sent < size; sent += chunk.length) {
				await withTimeout(writer.write(chunk), WAIT_MS, "write");
			}
			await withTimeout(writer.close(), WAIT_MS, "close");
		});
		const next = await readWithTimeout(
			(to.incomingUnidirectionalStreams as ReadableStream<unknown>).getReader(),
			WAIT_MS,
			"accept",
		);
		if (next.done) throw new Error("no incoming stream");
		const r = (next.value as ReadableStream<Uint8Array>).getReader();
		const read = await outcome(async () => {
			let bytes = 0;
			for (let reads = 0; reads <= size; reads++) {
				const x = await readWithTimeout(r, WAIT_MS, `read at ${bytes}`);
				if (x.done) return bytes;
				bytes += x.value.length;
				await sleep(3);
			}
			throw new Error("more reads than bytes");
		});
		return { read, written: await written };
	});
}

/**
 * `count` reads issued at once on a client's datagram readable of
 * `datagramsReadableType: "bytes"`, then one datagram sent per read, each
 * only after the previous read settled: every read gets its own datagram.
 */
async function concurrentDatagramReads(
	engine: Engine,
	mode: "default" | "byob",
	count: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession({ datagramsReadableType: "bytes" });
		const session = await rig.session();
		const readable = client.datagrams.readable as ReadableStream<Uint8Array>;
		const read: () => Promise<{ done: boolean; value?: Uint8Array }> =
			mode === "byob"
				? (() => {
						const r = (
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" });
						return () =>
							readWithTimeout(
								r as unknown as Parameters<
									typeof readWithTimeout<Uint8Array, [Uint8Array]>
								>[0],
								WAIT_MS,
								"byob read",
								new Uint8Array(8),
							);
					})()
				: (() => {
						const r = readable.getReader();
						return () => readWithTimeout(r, WAIT_MS, "read");
					})();
		const reads = Array.from({ length: count }, () => read());
		const results: unknown[] = [];
		for (let i = 0; i < count; i++) {
			await session.sendDatagram(Uint8Array.of(i + 1));
			results.push(
				await outcome(async () => {
					const r = await withTimeout(
						reads[i] as Promise<{ value?: Uint8Array }>,
						2000,
						`datagram read ${i + 1}`,
					);
					return Array.from(r.value ?? []);
				}),
			);
		}
		return results;
	});
}

/**
 * A read pending on a client's bytes datagram readable when `closer` ends
 * the session settles `done`, default and BYOB: a byte source must answer a
 * pending BYOB read with `respond(0)` after `close()`.
 */
async function pendingDatagramReadAtSessionEnd(
	engine: Engine,
	mode: "default" | "byob",
	closer: "client" | "server",
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession({ datagramsReadableType: "bytes" });
		const session = await rig.session();
		const readable = client.datagrams.readable as ReadableStream<Uint8Array>;
		const pending =
			mode === "byob"
				? readWithTimeout(
						(
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" }) as unknown as Parameters<
							typeof readWithTimeout<Uint8Array, [Uint8Array]>
						>[0],
						WAIT_MS,
						"pending byob read",
						new Uint8Array(1500),
					)
				: readWithTimeout(readable.getReader(), WAIT_MS, "pending read");
		// Let the read reach the source and park there before the close.
		await sleep(100);
		if (closer === "client") client.close();
		else session.close();
		const r = await outcome(() => pending);
		return "error" in r ? r.error.code : (r.ok as { done: boolean }).done;
	});
}

/**
 * The client opens `count` bidi streams and makes one write of `size` bytes
 * on each before the server accepts any, then closes it: every write and
 * close resolves and the server reads every byte of every stream and its
 * clean end. A write larger than the stream's send window parks until the
 * peer grants credit; with two parked writers the wasm client woke each from
 * the other's retry, a microtask loop that starved the event loop until
 * `backpressureTimeoutMs`. Each stream is closed, as every stream must be
 * (docs/SPEC.md, "Every stream must be finished").
 */
async function parkedWritesComplete(
	engine: Engine,
	count: number,
	size: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const writes: Promise<Outcome>[] = [];
		for (let i = 0; i < count; i++) {
			const writer = (
				await client.createBidirectionalStream()
			).writable.getWriter();
			writes.push(
				outcome(async () => {
					await withTimeout(
						writer.write(new Uint8Array(size)),
						WAIT_MS,
						"write",
					);
					await withTimeout(writer.close(), WAIT_MS, "close");
				}),
			);
		}
		const incoming = (
			session.incomingBidirectionalStreams as ReadableStream<{
				readable: ReadableStream<Uint8Array>;
			}>
		).getReader();
		const reads: Promise<Outcome>[] = [];
		for (let i = 0; i < count; i++) {
			const next = await readWithTimeout(incoming, WAIT_MS, "accept");
			if (next.done) throw new Error("no incoming stream");
			const r = next.value.readable.getReader();
			reads.push(
				outcome(async () => {
					let bytes = 0;
					for (;;) {
						const x = await readWithTimeout(r, WAIT_MS, `read at ${bytes}`);
						if (x.done) return bytes;
						bytes += x.value.length;
					}
				}),
			);
		}
		return {
			writes: await Promise.all(writes),
			reads: await Promise.all(reads),
		};
	});
}

const W3C_NAMES: Record<string, string> = {
	E_SESSION_CLOSED: "InvalidStateError",
	E_STREAM_RESET: "AbortError",
	E_STOP_SENDING: "AbortError",
	E_LIMIT_EXCEEDED: "QuotaExceededError",
};

/**
 * Every facade failure of one session, under `strictW3CErrors` on or off: a
 * peer stop-sending on a bidi and a uni writable (and the writer's `closed`),
 * a peer reset on a bidi and an incoming uni readable, the client's own uni
 * cap, and after the server closes the session a pending read, a stream
 * write, both stream opens, a datagram write and a `createWritable()` write.
 */
async function facadeErrorShapes(engine: Engine, strict: boolean) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession(
			{ strictW3CErrors: strict },
			{ maxStreamsPerSessionUni: 2 },
		);
		const session = await rig.session();
		const shape = async (fn: () => Promise<unknown>) => {
			try {
				await withTimeout(fn(), WAIT_MS, "facade failure");
				return "no error";
			} catch (error) {
				const e = error as {
					name?: unknown;
					code?: unknown;
					source?: unknown;
					streamErrorCode?: unknown;
				};
				return {
					name: e.name,
					code: e.code,
					source: e.source ?? null,
					streamErrorCode: e.streamErrorCode ?? null,
				};
			}
		};
		const writeUntilFails = (w: WritableStreamDefaultWriter<Uint8Array>) =>
			shape(async () => {
				for (let i = 0; i < 100; i++) {
					await w.write(Uint8Array.of(i));
					await sleep(20);
				}
			});
		const out: Record<string, unknown> = {};

		const bidi = await client.createBidirectionalStream();
		const bidiWriter = bidi.writable.getWriter();
		await bidiWriter.write(Uint8Array.of(1));
		const accepted = await readWithTimeout(
			session.incomingBidirectionalStreams.getReader(),
			WAIT_MS,
			"accept bidi",
		);
		if (accepted.done) throw new Error("no incoming bidi stream");
		await accepted.value.readable.cancel(5);
		out.bidiWriteAfterPeerStop = await writeUntilFails(bidiWriter);
		out.writerClosedAfterPeerStop = await shape(() => bidiWriter.closed);
		await accepted.value.writable.abort(6);
		const bidiReader = bidi.readable.getReader();
		out.bidiReadAfterPeerReset = await shape(async () => {
			for (;;) {
				const r = await readWithTimeout(bidiReader, WAIT_MS, "read");
				if (r.done) return;
			}
		});

		const uniWriter = (await client.createUnidirectionalStream()).getWriter();
		await uniWriter.write(Uint8Array.of(1));
		const uni = await readWithTimeout(
			session.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"accept uni",
		);
		if (uni.done) throw new Error("no incoming uni stream");
		await uni.value.cancel(7);
		out.uniWriteAfterPeerStop = await writeUntilFails(uniWriter);

		const serverUni = (await session.createUnidirectionalStream()).getWriter();
		await serverUni.write(Uint8Array.of(1));
		const incomingUni = await readWithTimeout(
			client.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"client accept uni",
		);
		if (incomingUni.done) throw new Error("no incoming uni stream");
		await serverUni.abort(8);
		const incomingReader = incomingUni.value.getReader();
		out.incomingUniReadAfterPeerReset = await shape(async () => {
			for (;;) {
				const r = await readWithTimeout(incomingReader, WAIT_MS, "read");
				if (r.done) return;
			}
		});

		// The stopped uni stream gave its slot back: two more fill the cap.
		await client.createUnidirectionalStream();
		await client.createUnidirectionalStream();
		out.uniOverOwnCap = await shape(() => client.createUnidirectionalStream());

		const open = await client.createBidirectionalStream();
		const openWriter = open.writable.getWriter();
		await openWriter.write(Uint8Array.of(1));
		const openReader = open.readable.getReader();
		const pendingRead = shape(() =>
			readWithTimeout(openReader, WAIT_MS, "read across close"),
		);
		session.close({ code: 2 });
		await withTimeout(client.closed, WAIT_MS, "client closed").catch(() => {});
		out.readAcrossClose = await pendingRead;
		out.streamWriteAfterClose = await shape(() =>
			openWriter.write(Uint8Array.of(1)),
		);
		out.createBidiAfterClose = await shape(() =>
			client.createBidirectionalStream(),
		);
		out.createUniAfterClose = await shape(() =>
			client.createUnidirectionalStream(),
		);
		out.datagramWriteAfterClose = await shape(() =>
			client.datagrams.writable.getWriter().write(Uint8Array.of(1)),
		);
		out.createWritableWriteAfterClose = await shape(() =>
			client.datagrams.createWritable().getWriter().write(Uint8Array.of(1)),
		);
		out.createWritableThrowsAfterClose = await shape(async () => {
			client.datagrams.createWritable();
		});
		return out;
	});
}

/** What `facadeErrorShapes` must report: one name per code, from SPEC's table. */
function expectedFacadeErrorShapes(strict: boolean) {
	const err = (
		code: string,
		source: "stream" | "session",
		streamErrorCode: number | null = null,
	) => ({
		name: strict ? W3C_NAMES[code] : "WebTransportError",
		code,
		source,
		streamErrorCode,
	});
	return {
		bidiWriteAfterPeerStop: err("E_STOP_SENDING", "stream", 5),
		writerClosedAfterPeerStop: err("E_STOP_SENDING", "stream", 5),
		bidiReadAfterPeerReset: err("E_STREAM_RESET", "stream", 6),
		uniWriteAfterPeerStop: err("E_STOP_SENDING", "stream", 7),
		incomingUniReadAfterPeerReset: err("E_STREAM_RESET", "stream", 8),
		uniOverOwnCap: err("E_LIMIT_EXCEEDED", "session"),
		readAcrossClose: err("E_SESSION_CLOSED", "session"),
		streamWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createBidiAfterClose: err("E_SESSION_CLOSED", "session"),
		createUniAfterClose: err("E_SESSION_CLOSED", "session"),
		datagramWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createWritableWriteAfterClose: err("E_SESSION_CLOSED", "session"),
		createWritableThrowsAfterClose: err("E_SESSION_CLOSED", "session"),
	};
}

const IDLE_STREAM_AT_SESSION_END = {
	write: SESSION_CLOSED,
	writeAgain: SESSION_CLOSED,
};
const IDLE_BIDI_AT_SESSION_END = {
	...IDLE_STREAM_AT_SESSION_END,
	read: SESSION_CLOSED,
};

const CONNECT_TIME_OPTIONS: [string, unknown][] = [
	["congestionControl", "low-latency"],
	["allowPooling", false],
	["requireUnreliable", true],
	[
		"serverCertificateHashes",
		[{ algorithm: "sha-256", value: new Uint8Array(32) }],
	],
	["tls", { insecureSkipVerify: true }],
	["limits", { maxDatagramSize: 1000 }],
	["certHashBase64", "AAAA"],
	["caPem", "-----BEGIN CERTIFICATE-----"],
];

type BudgetSession = {
	sendDatagram(data: Uint8Array): Promise<void>;
	incomingDatagrams(): AsyncIterable<Uint8Array>;
	metricsSnapshot(): { queuedBytes: number };
	close(info?: { code?: number; reason?: string }): void;
};

type BudgetRig = {
	session: BudgetSession;
	client: ClientTransport;
	/** Server backpressure counters since the rig started. */
	counters(): { wait: number; timeout: number };
	/** The server's datagram drop counters since the rig started. */
	drops(): { dropped: number; tooLarge: number | undefined };
	/** The server's `limitExceededCount`. */
	limitExceeded(): number;
	/** The server's `queuedBytesGlobal`. */
	queuedBytesGlobal(): number;
	close(): Promise<void>;
};

/**
 * A root server (every `limits` field, server metrics) with one W3C client
 * connected. `/portable` takes neither the byte budgets nor exposes server
 * metrics, so the datagram budget cases go through the root entry points.
 */
async function startBudgetRig(
	engine: Engine,
	limits: Record<string, number>,
	clientLimits: Record<string, number> = {},
): Promise<BudgetRig> {
	let accepted: (s: BudgetSession) => void = () => {};
	const nextSession = withTimeout(
		new Promise<BudgetSession>((r) => {
			accepted = r;
		}),
		WAIT_MS,
		`${engine} budget session`,
	);
	if (engine === "native") {
		const port = nextPort(10100, 1000);
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port,
			tls: nativeTls,
			limits,
			onSession: (s) => accepted(s),
		});
		const client = new WebTransport(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
			limits: clientLimits,
		});
		const close = async () => {
			client.close();
			await withTimeout(server.close(), WAIT_MS, "native root close");
		};
		try {
			await withTimeout(client.ready, WAIT_MS, "native client ready");
			const session = await nextSession;
			return {
				session,
				client,
				counters() {
					const m = server.metricsSnapshot();
					return {
						wait: m.backpressureWaitCount,
						timeout: m.backpressureTimeoutCount,
					};
				},
				drops() {
					const m = server.metricsSnapshot();
					return {
						dropped: m.datagramsDropped,
						tooLarge: m.datagramsDroppedTooLarge,
					};
				},
				limitExceeded: () => server.metricsSnapshot().limitExceededCount,
				queuedBytesGlobal: () => server.metricsSnapshot().queuedBytesGlobal,
				close,
			};
		} catch (error) {
			await close();
			throw error;
		}
	}
	const wasm = wasmModule;
	if (!wasm) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
	const server = await createWasmRootServer({
		host: serverAddr.address,
		port: serverAddr.port,
		tls: { allowSelfSigned: true },
		limits,
		wasm,
		bind: async () => relay.endpoint(serverAddr),
		onSession: (s) => accepted(s),
	});
	const managers: { close(): void }[] = [];
	const close = async () => {
		for (const m of managers) m.close();
		await withTimeout(server.close(), WAIT_MS, "wasm root close");
	};
	try {
		const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
		const { session: clientSession, manager } = await withTimeout(
			connectWasm(
				wasm,
				relay.endpoint(addr),
				"localhost",
				`${addr.address}:${addr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
				{ certHashBase64: server.certHashBase64, limits: clientLimits },
			),
			WAIT_MS,
			"wasm client connect",
		);
		managers.push(manager);
		const client = new WasmWebTransport(clientSession);
		await withTimeout(client.ready, WAIT_MS, "wasm client ready");
		const session = await nextSession;
		return {
			session,
			client,
			counters() {
				const m = server.metricsSnapshot();
				return {
					wait: m.backpressureWaitCount,
					timeout: m.backpressureTimeoutCount,
				};
			},
			drops() {
				const m = server.metricsSnapshot();
				return {
					dropped: m.datagramsDropped,
					tooLarge: m.datagramsDroppedTooLarge,
				};
			},
			limitExceeded: () => server.metricsSnapshot().limitExceededCount,
			queuedBytesGlobal: () => server.metricsSnapshot().queuedBytesGlobal,
			close,
		};
	} catch (error) {
		await close();
		throw error;
	}
}

async function withBudgetRig<T>(
	engine: Engine,
	limits: Record<string, number>,
	fn: (rig: BudgetRig) => Promise<T>,
	clientLimits?: Record<string, number>,
): Promise<T> {
	const rig = await startBudgetRig(engine, limits, clientLimits);
	try {
		return await fn(rig);
	} finally {
		await rig.close();
	}
}

/**
 * The client opens a uni stream and a bidi stream and writes 700 and 300
 * bytes; the server application has not taken either. What the server's
 * session and global queues charge for them, then what the server reads once
 * it takes the uni stream.
 */
async function unacceptedPeerStreams(engine: Engine) {
	return withBudgetRig(engine, {}, async (rig) => {
		const uni = await rig.client.createUnidirectionalStream();
		const uniWriter = uni.getWriter();
		const bidi = await rig.client.createBidirectionalStream();
		const bidiWriter = bidi.writable.getWriter();
		await withTimeout(uniWriter.write(new Uint8Array(700)), WAIT_MS, "uni");
		await withTimeout(bidiWriter.write(new Uint8Array(300)), WAIT_MS, "bidi");
		await sleep(400);
		const charged = {
			session: rig.session.metricsSnapshot().queuedBytes,
			global: rig.queuedBytesGlobal(),
		};
		const incoming = (
			rig.session as unknown as {
				incomingUnidirectionalStreams: ReadableStream<
					ReadableStream<Uint8Array>
				>;
			}
		).incomingUnidirectionalStreams.getReader();
		const taken = await readWithTimeout(incoming, WAIT_MS, "take uni");
		const reader = (taken.value as ReadableStream<Uint8Array>).getReader();
		let read = 0;
		while (read < 700) {
			const chunk = await readWithTimeout(reader, WAIT_MS, "read uni");
			if (chunk.done) break;
			read += chunk.value.byteLength;
		}
		reader.releaseLock();
		incoming.releaseLock();
		return { charged, read, held: [uniWriter, bidiWriter].length };
	});
}

/**
 * A client with a 4096-byte session budget that does not read while the
 * server sends 30 paced 1000-byte datagrams; then it reads what it kept.
 * Every datagram is either delivered or counted in the client's
 * `getStats().datagrams.droppedIncoming`.
 */
async function clientDatagramDrops(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession(
			{},
			{
				maxQueuedBytesPerSession: 4096,
				maxQueuedBytesPerStream: 4096,
			},
		);
		const session = await rig.session();
		const SENT = 30;
		for (let i = 0; i < SENT; i++) {
			await session.sendDatagram(new Uint8Array(1000).fill(i));
			await sleep(5);
		}
		await sleep(300);
		const reader = client.datagrams.readable.getReader();
		let delivered = 0;
		for (;;) {
			const next = await readWithTimeout(reader, 300, "datagram").catch(
				() => null,
			);
			if (!next || next.done) break;
			delivered++;
		}
		reader.releaseLock();
		const stats = await withTimeout<{
			datagrams?: { droppedIncoming?: number };
		}>(client.getStats(), WAIT_MS, "getStats");
		const dropped = stats.datagrams?.droppedIncoming ?? 0;
		return {
			accounted: delivered + dropped,
			someDropped: dropped > 0,
			someDelivered: delivered > 0,
		};
	});
}

/** A budget no datagram of `NEVER_FITS` bytes can ever fit. */
const TINY_BUDGET = {
	maxQueuedBytesPerSession: 100,
	maxQueuedBytesPerStream: 100,
};
const NEVER_FITS = 200;
const SHORT_BACKPRESSURE_MS = 300;

/** How a send ended and whether it took about `expectedMs` or returned at once. */
async function timedSend(send: () => Promise<void>, expectedMs = 0) {
	const start = performance.now();
	const result = await outcome(() =>
		withTimeout(send(), WAIT_MS, "datagram send"),
	);
	const elapsed = performance.now() - start;
	const timing =
		elapsed < 100
			? "immediate"
			: expectedMs > 0 &&
					elapsed >= expectedMs - 50 &&
					elapsed < expectedMs + 1000
				? "after the timeout"
				: `${Math.round(elapsed)} ms`;
	return { result, timing };
}

function counterDelta(
	rig: BudgetRig,
	before: { wait: number; timeout: number },
) {
	const now = rig.counters();
	return {
		wait: now.wait - before.wait,
		timeout: now.timeout - before.timeout,
	};
}

/**
 * The client fills the server session's 2200-byte budget with one unread
 * 1050-byte datagram, so a 1200-byte server send cannot fit until the
 * application reads it.
 */
async function fillServerBudget(rig: BudgetRig) {
	const writer = rig.client.datagrams.writable.getWriter();
	await withTimeout(
		writer.write(new Uint8Array(1050).fill(1)),
		WAIT_MS,
		"client datagram write",
	);
	writer.releaseLock();
	const deadline = performance.now() + WAIT_MS;
	while (rig.session.metricsSnapshot().queuedBytes < 1050) {
		if (performance.now() > deadline) {
			throw new Error("server budget never filled");
		}
		await sleep(10);
	}
}

/**
 * Fill the server session's 2200-byte budget to 2100 bytes with two unread
 * datagrams, so a server send of more than 100 bytes waits while several of
 * them still fit under the 2200-byte cap on bytes waiting to be sent. Needs
 * {@link FULLY_FILLABLE_BUDGET}: native stops reading datagrams while one of
 * `maxDatagramSize` would not fit.
 */
async function fillServerBudgetFully(rig: BudgetRig) {
	const writer = rig.client.datagrams.writable.getWriter();
	for (let i = 0; i < 2; i += 1) {
		await withTimeout(
			writer.write(new Uint8Array(1050).fill(1)),
			WAIT_MS,
			"client datagram write",
		);
	}
	writer.releaseLock();
	const deadline = performance.now() + WAIT_MS;
	while (rig.session.metricsSnapshot().queuedBytes < 2100) {
		if (performance.now() > deadline) {
			throw new Error("server budget never filled");
		}
		await sleep(10);
	}
}

const FILLABLE_BUDGET = {
	maxQueuedBytesPerSession: 2200,
	maxQueuedBytesPerStream: 2200,
};
const FULLY_FILLABLE_BUDGET = { ...FILLABLE_BUDGET, maxDatagramSize: 1050 };

type TlsServer = {
	updateCert(tls: unknown): Promise<void>;
	updateTls(tls: unknown): Promise<void>;
	replaceSniCerts(sni: unknown): Promise<void>;
	upsertSniCert(entry: unknown): Promise<void>;
	removeSniCert(serverName: unknown): Promise<void>;
	setUnknownSniPolicy(policy: unknown): Promise<void>;
	tlsSnapshot(): { unknownSniPolicy: string; sniServerNames: string[] };
	close(): Promise<void>;
};

/** Start each engine's root server with `tls` (wasm adds `allowSelfSigned`). */
async function startTlsServer(
	engine: Engine,
	tls: Record<string, unknown> = {},
): Promise<TlsServer> {
	if (engine === "native") {
		return createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: { ...nativeTls, ...tls } as never,
			onSession: () => {},
		}) as unknown as TlsServer;
	}
	if (!wasmModule) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const addr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
	return (await createWasmRootServer({
		host: addr.address,
		port: addr.port,
		tls: { allowSelfSigned: true, ...tls } as never,
		wasm: wasmModule,
		bind: async () => relay.endpoint(addr),
		onSession: () => {},
	})) as unknown as TlsServer;
}

/** The code a call fails with, or "accepted". */
async function codeOf(call: () => unknown): Promise<string> {
	const result = await outcome(call);
	return "error" in result ? String(result.error.code) : "accepted";
}

const TLS_ARGUMENT_REFUSALS: [string, (s: TlsServer) => unknown, string][] = [
	[
		"updateCert() with only certPem",
		(s) => s.updateCert({ certPem: nativeTls.certPem }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateCert(undefined)",
		(s) => s.updateCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateCert() with numeric PEM",
		(s) => s.updateCert({ certPem: 5, keyPem: 5 }),
		"E_INVALID_ARGUMENT",
	],
	[
		"setUnknownSniPolicy(undefined)",
		(s) => s.setUnknownSniPolicy(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with unknownSniPolicy 3",
		(s) => s.updateTls({ unknownSniPolicy: 3 }),
		"E_INVALID_ARGUMENT",
	],
	["updateTls(undefined)", (s) => s.updateTls(undefined), "E_INVALID_ARGUMENT"],
	[
		"updateTls() with sni 'x'",
		(s) => s.updateTls({ sni: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniUpsert 'x'",
		(s) => s.updateTls({ sniUpsert: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniRemove 'x'",
		(s) => s.updateTls({ sniRemove: "x" }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with sniRemove [5]",
		(s) => s.updateTls({ sniRemove: [5] }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with a numeric serverName in sni",
		(s) => s.updateTls({ sni: [{ ...nativeTls, serverName: 5 }] }),
		"E_INVALID_ARGUMENT",
	],
	[
		"updateTls() with caPem",
		(s) => s.updateTls({ caPem: "x" }),
		"E_UNSUPPORTED_ARGUMENT",
	],
	[
		"updateTls() with serverName",
		(s) => s.updateTls({ serverName: "x" }),
		"E_UNSUPPORTED_ARGUMENT",
	],
	["removeSniCert(5)", (s) => s.removeSniCert(5), "E_INVALID_ARGUMENT"],
	[
		"removeSniCert(undefined)",
		(s) => s.removeSniCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	["replaceSniCerts('x')", (s) => s.replaceSniCerts("x"), "E_INVALID_ARGUMENT"],
	[
		"replaceSniCerts(undefined)",
		(s) => s.replaceSniCerts(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"replaceSniCerts() with a numeric serverName",
		(s) => s.replaceSniCerts([{ ...nativeTls, serverName: 5 }]),
		"E_INVALID_ARGUMENT",
	],
	[
		"upsertSniCert(undefined)",
		(s) => s.upsertSniCert(undefined),
		"E_INVALID_ARGUMENT",
	],
	[
		"upsertSniCert() with a numeric serverName",
		(s) => s.upsertSniCert({ ...nativeTls, serverName: 5 }),
		"E_INVALID_ARGUMENT",
	],
];

function tlsArgumentCases(): ParityCase[] {
	return [
		{
			name: "the server TLS methods refuse malformed arguments with the same code and change nothing",
			expected: {
				codes: Object.fromEntries(
					TLS_ARGUMENT_REFUSALS.map(([name, , code]) => [name, code]),
				),
				snapshot: { unknownSniPolicy: "reject", sniServerNames: [] },
			},
			async run(engine) {
				const server = await startTlsServer(engine);
				try {
					const codes: Record<string, string> = {};
					for (const [name, call] of TLS_ARGUMENT_REFUSALS) {
						codes[name] = await codeOf(() => call(server));
					}
					const { unknownSniPolicy, sniServerNames } = server.tlsSnapshot();
					return { codes, snapshot: { unknownSniPolicy, sniServerNames } };
				} finally {
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			},
		},
		{
			name: "createServer refuses the client-only tls.caPem and tls.serverName with E_UNSUPPORTED_ARGUMENT",
			expected: {
				caPem: "E_UNSUPPORTED_ARGUMENT",
				serverName: "E_UNSUPPORTED_ARGUMENT",
				emptyCaPem: "accepted",
			},
			async run(engine) {
				const start = async (tls: Record<string, unknown>) =>
					codeOf(async () => {
						const server = await startTlsServer(engine, tls);
						await withTimeout(server.close(), WAIT_MS, "server close");
					});
				return {
					caPem: await start({ caPem: nativeTls.certPem }),
					serverName: await start({ serverName: "example.test" }),
					emptyCaPem: await start({ caPem: "" }),
				};
			},
		},
	];
}

function datagramBudgetCases(): ParityCase[] {
	return [
		{
			name: "a server sendDatagram on a full byte budget waits and sends once the application reads",
			expected: {
				whileFull: "pending",
				read: { ok: 1 },
				send: { ok: "undefined" },
				counters: { wait: 1, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(engine, FILLABLE_BUDGET, async (rig) => {
					await fillServerBudget(rig);
					const before = rig.counters();
					const send = rig.session.sendDatagram(new Uint8Array(1200));
					send.catch(() => {});
					const whileFull = await settledWithin(send, 200);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					const read = await outcome(async () => {
						const next = await nextWithTimeout(iterator, WAIT_MS, "read");
						return next.value?.[0];
					});
					const sent = await outcome(() => withTimeout(send, WAIT_MS, "send"));
					return {
						whileFull,
						read,
						send: sent,
						counters: counterDelta(rig, before),
					};
				});
			},
		},
		{
			name: "a server sendDatagram that never fits rejects with E_BACKPRESSURE_TIMEOUT after backpressureTimeoutMs",
			expected: {
				send: {
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				},
				fits: { result: { ok: "undefined" }, timing: "immediate" },
				counters: { wait: 1, timeout: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						await fillServerBudget(rig);
						const before = rig.counters();
						const send = await timedSend(
							() => rig.session.sendDatagram(new Uint8Array(1200)),
							SHORT_BACKPRESSURE_MS,
						);
						const counters = counterDelta(rig, before);
						const fits = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(50)),
						);
						return { send, fits, counters };
					},
				);
			},
		},
		{
			name: "a waiting server sendDatagram counts once in backpressureWaitCount however often it is retried",
			expected: {
				first: {
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				},
				second: { ok: "undefined" },
				counters: { wait: 2, timeout: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						await fillServerBudget(rig);
						const before = rig.counters();
						const firstSend = timedSend(
							() => rig.session.sendDatagram(new Uint8Array(1200)),
							SHORT_BACKPRESSURE_MS,
						);
						await sleep(50);
						const secondSend = rig.session.sendDatagram(new Uint8Array(50));
						secondSend.catch(() => {});
						const first = await firstSend;
						const second = await outcome(() =>
							withTimeout(secondSend, WAIT_MS, "second send"),
						);
						return { first, second, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "a server sendDatagram larger than maxQueuedBytesPerSession fails with E_QUEUE_FULL at once and never waits",
			expected: {
				send: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 0, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						const before = rig.counters();
						const send = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(NEVER_FITS)),
						);
						return { send, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "a server sendDatagram that would take the bytes waiting to be sent past maxQueuedBytesPerSession fails with E_QUEUE_FULL at once",
			expected: {
				first: "pending",
				second: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 1, timeout: 0 },
				firstAfterRead: { ok: "undefined" },
				afterRelease: { result: { ok: "undefined" }, timing: "immediate" },
			},
			async run(engine) {
				return withBudgetRig(engine, FILLABLE_BUDGET, async (rig) => {
					await fillServerBudget(rig);
					const before = rig.counters();
					const pending = rig.session.sendDatagram(new Uint8Array(1200));
					pending.catch(() => {});
					const first = await settledWithin(pending, 100);
					const second = await timedSend(() =>
						rig.session.sendDatagram(new Uint8Array(1200)),
					);
					const counters = counterDelta(rig, before);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					await nextWithTimeout(iterator, WAIT_MS, "read");
					const firstAfterRead = await outcome(() =>
						withTimeout(pending, WAIT_MS, "send"),
					);
					const afterRelease = await timedSend(() =>
						rig.session.sendDatagram(new Uint8Array(1200)),
					);
					return { first, second, counters, firstAfterRead, afterRelease };
				});
			},
		},
		{
			name: "server sendDatagrams waiting on backpressure hold at most maxQueuedBytesPerSession bytes: the rest of 20000 fail with E_QUEUE_FULL at once",
			expected: { waiting: 1, refused: 19_999, otherOutcomes: 0 },
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: 3000 },
					async (rig) => {
						await fillServerBudget(rig);
						const payload = new Uint8Array(1200);
						let refused = 0;
						let otherOutcomes = 0;
						const sends = Array.from({ length: 20_000 }, () =>
							rig.session.sendDatagram(payload).then(
								() => {
									otherOutcomes += 1;
								},
								(error: { code?: string }) => {
									if (error?.code === "E_QUEUE_FULL") refused += 1;
									else otherOutcomes += 1;
								},
							),
						);
						const deadline = performance.now() + WAIT_MS;
						while (refused + otherOutcomes < 19_999) {
							if (performance.now() > deadline) break;
							await sleep(10);
						}
						const waiting = sends.length - refused - otherOutcomes;
						const result = { waiting, refused, otherOutcomes };
						rig.session.close({ code: 1 });
						await withTimeout(Promise.all(sends), WAIT_MS, "parked sends");
						return result;
					},
				);
			},
		},
		{
			name: "an oversize server sendDatagram fails with E_QUEUE_FULL at once and never waits",
			expected: {
				send: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 0, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						const before = rig.counters();
						const send = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(5000)),
						);
						return { send, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		...(["server", "client"] as const).map(
			(closer): ParityCase => ({
				name: `a waiting server sendDatagram rejects with E_SESSION_CLOSED as soon as the ${closer} closes the session`,
				expected: {
					send: {
						result: {
							error: { code: "E_SESSION_CLOSED", message: "E_SESSION_CLOSED" },
						},
						timing: "immediate",
					},
					counters: { wait: 1, timeout: 0 },
				},
				async run(engine) {
					return withBudgetRig(
						engine,
						{ ...FILLABLE_BUDGET, backpressureTimeoutMs: 3000 },
						async (rig) => {
							await fillServerBudget(rig);
							const before = rig.counters();
							const pending = rig.session.sendDatagram(new Uint8Array(1200));
							pending.catch(() => {});
							await sleep(100);
							if (closer === "server") rig.session.close({ code: 1 });
							else rig.client.close();
							const send = await timedSend(() => pending);
							return { send, counters: counterDelta(rig, before) };
						},
					);
				},
			}),
		),
		{
			name: "concurrent server sendDatagrams on a full budget each time out on their own deadline",
			expected: {
				sends: Array(5).fill({
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				}),
				counters: { wait: 5, timeout: 5 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{
						...FULLY_FILLABLE_BUDGET,
						backpressureTimeoutMs: SHORT_BACKPRESSURE_MS,
					},
					async (rig) => {
						await fillServerBudgetFully(rig);
						const before = rig.counters();
						const sends = await Promise.all(
							Array.from({ length: 5 }, () =>
								timedSend(
									() => rig.session.sendDatagram(new Uint8Array(200)),
									SHORT_BACKPRESSURE_MS,
								),
							),
						);
						return { sends, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "concurrent server sendDatagrams on a full budget all send once the application reads",
			// Each failed attempt counts, and on native two sends retrying at
			// once can briefly crowd each other out, so only the floor is fixed.
			expected: {
				sends: Array(5).fill({ ok: "undefined" }),
				counters: { waitsAtLeastOnePerSend: true, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(engine, FULLY_FILLABLE_BUDGET, async (rig) => {
					await fillServerBudgetFully(rig);
					const before = rig.counters();
					const pending = Array.from({ length: 5 }, () =>
						rig.session.sendDatagram(new Uint8Array(200)),
					);
					for (const p of pending) p.catch(() => {});
					await sleep(100);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					await nextWithTimeout(iterator, WAIT_MS, "read");
					const sends = await Promise.all(
						pending.map((p) => outcome(() => withTimeout(p, WAIT_MS, "send"))),
					);
					const { wait, timeout } = counterDelta(rig, before);
					return {
						sends,
						counters: { waitsAtLeastOnePerSend: wait >= 5, timeout },
					};
				});
			},
		},
		{
			name: "two unread datagrams filling maxQueuedBytesPerSession are both delivered once the application reads",
			expected: { lengths: [1050, 1050], dropped: 0 },
			async run(engine) {
				return withBudgetRig(engine, FULLY_FILLABLE_BUDGET, async (rig) => {
					await fillServerBudgetFully(rig);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					const lengths: (number | string)[] = [];
					for (let i = 0; i < 2; i += 1) {
						const next = await nextWithTimeout(iterator, 1000, "read").catch(
							() => null,
						);
						lengths.push(next && !next.done ? next.value.byteLength : "none");
					}
					return { lengths, dropped: rig.drops().dropped };
				});
			},
		},
		{
			name: "a server stream open waiting for a slot counts one refusal in limitExceededCount, however long it waits",
			expected: {
				plain: { error: { code: "E_LIMIT_EXCEEDED" } },
				waited: { error: { code: "E_BACKPRESSURE_TIMEOUT" } },
				counted: { plain: 1, waited: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ maxStreamsPerSessionBidi: 1, backpressureTimeoutMs: 600 },
					async (rig) => {
						const session = rig.session as unknown as {
							createBidirectionalStream(options?: {
								waitUntilAvailable?: boolean;
							}): Promise<unknown>;
						};
						const held = await session.createBidirectionalStream();
						const code = async (open: () => Promise<unknown>) => {
							const result = await outcome(open);
							return "error" in result
								? { error: { code: result.error.code } }
								: result;
						};
						const before = rig.limitExceeded();
						const plain = await code(() => session.createBidirectionalStream());
						const afterPlain = rig.limitExceeded();
						const waited = await code(() =>
							session.createBidirectionalStream({ waitUntilAvailable: true }),
						);
						const counted = {
							plain: afterPlain - before,
							waited: rig.limitExceeded() - afterPlain,
						};
						// Still referenced: a collected native stream gives its slot back.
						expect(held).toBeDefined();
						return { plain, waited, counted };
					},
				);
			},
		},
		{
			name: "parked server sendDatagrams go out in call order and the waiting-bytes cap refuses the last call",
			// Two 1050-byte client datagrams leave 100 of the 2200 bytes; four
			// 500-byte sends fit under the 2200-byte cap on waiting bytes, the
			// fifth does not.
			expected: {
				refused: [{ tag: 5, code: "E_QUEUE_FULL" }],
				sent: [1, 2, 3, 4],
				received: [1, 2, 3, 4],
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FULLY_FILLABLE_BUDGET, backpressureTimeoutMs: 4000 },
					async (rig) => {
						await fillServerBudgetFully(rig);
						const sent: number[] = [];
						const refused: { tag: number; code?: string }[] = [];
						const sends = [1, 2, 3, 4, 5].map((tag) =>
							rig.session.sendDatagram(new Uint8Array(500).fill(tag)).then(
								() => {
									sent.push(tag);
								},
								(error: { code?: string }) => {
									refused.push({ tag, code: error?.code });
								},
							),
						);
						await sleep(100);
						const iterator = rig.session
							.incomingDatagrams()
							[Symbol.asyncIterator]();
						// One read frees 1050 bytes; each send gives its bytes back as
						// soon as it is out, so all four go through that gap.
						await nextWithTimeout(iterator, WAIT_MS, "read");
						await withTimeout(Promise.all(sends), WAIT_MS, "sends");
						const reader = rig.client.datagrams.readable.getReader();
						const received: number[] = [];
						for (let i = 0; i < 4; i += 1) {
							const { done, value } = await readWithTimeout(
								reader,
								WAIT_MS,
								"client datagram",
							);
							if (done) break;
							received.push(value[0] as number);
						}
						reader.releaseLock();
						return { refused, sent, received };
					},
				);
			},
		},
		{
			name: "a client datagram send that does not fit its byte budget fails with E_QUEUE_FULL at once",
			expected: {
				write: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{},
					async (rig) => {
						const writer = rig.client.datagrams.writable.getWriter();
						const write = await timedSend(() =>
							writer.write(new Uint8Array(NEVER_FITS)),
						);
						writer.releaseLock();
						return { write };
					},
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
				);
			},
		},
	];
}

type StreamOpener = {
	createBidirectionalStream(options?: {
		waitUntilAvailable?: boolean;
	}): Promise<unknown>;
	createUnidirectionalStream(options?: {
		waitUntilAvailable?: boolean;
	}): Promise<unknown>;
	close(): void;
};

/**
 * A root server and a W3C client of `engine` with their own `limits` (the
 * `/portable` server takes no uni cap). `session` is the server's end. With
 * `rootClient` the client is the engine's own session (`connect()` /
 * `connectWasm()`) instead of the W3C facade.
 */
async function rootPair(
	engine: Engine,
	serverLimits: Record<string, number>,
	clientLimits: Record<string, number>,
	rootClient = false,
) {
	const accepted: StreamOpener[] = [];
	const cleanup: (() => unknown)[] = [];
	let client: ClientTransport;
	let closeServer: () => unknown;
	if (engine === "native") {
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits: serverLimits,
			onSession: (session) => {
				accepted.push(session);
			},
		});
		closeServer = () => server.close();
		cleanup.push(closeServer);
		const url = `https://127.0.0.1:${server.address.port}`;
		const clientOptions = {
			tls: { insecureSkipVerify: true },
			limits: clientLimits,
		};
		client = rootClient
			? ((await withTimeout(
					connectNative(url, clientOptions),
					WAIT_MS,
					"native connect",
				)) as unknown as ClientTransport)
			: new WebTransport(url, clientOptions);
	} else {
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
		const server = await createWasmRootServer({
			host: serverAddr.address,
			port: serverAddr.port,
			tls: { allowSelfSigned: true },
			limits: serverLimits,
			wasm: wasmModule,
			bind: async () => relay.endpoint(serverAddr),
			onSession: (session) => {
				accepted.push(session);
			},
		});
		closeServer = () => server.close();
		cleanup.push(closeServer);
		const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
		const { session, manager } = await withTimeout(
			connectWasm(
				wasmModule,
				relay.endpoint(addr),
				"localhost",
				`${addr.address}:${addr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
				{ certHashBase64: server.certHashBase64, limits: clientLimits },
			),
			WAIT_MS,
			"wasm client connect",
		);
		cleanup.unshift(() => manager.close());
		client = rootClient
			? (session as unknown as ClientTransport)
			: new WasmWebTransport(session);
	}
	cleanup.unshift(() => client.close());
	const close = async () => {
		for (const fn of cleanup)
			await withTimeout(Promise.resolve(fn()), WAIT_MS, "pair close");
	};
	try {
		await withTimeout(client.ready, WAIT_MS, `${engine} client ready`);
		const deadline = Date.now() + WAIT_MS;
		while (accepted.length === 0) {
			if (Date.now() > deadline)
				throw new Error(`${engine}: no server session`);
			await sleep(5);
		}
		// A wasm end grants its stream credit by capsule once its session is up
		// and holds a capsule-speaking peer to it, so a wasm server opening past
		// the client's cap in that first round trip has its session closed
		// with WT_FLOW_CONTROL_ERROR (docs/PARITY_MATRIX.md, "WebTransport
		// stream credit"). Let the capsule land first.
		await sleep(50);
	} catch (error) {
		await close();
		throw error;
	}
	return {
		client,
		session: accepted[0] as StreamOpener,
		close,
		closeServer: () => closeServer(),
	};
}

type CreditSide = "client" | "server";
type CreditKind = "bidi" | "uni";
type CreditMode = "no wait" | "wait" | "wait, then the opener closes";

const CREDIT_TIMEOUT_MS = 500;
/** Opens tried before the peer's credit must have run out (native: cap + 16 QUIC headroom). */
const MAX_CREDIT_OPENS = 40;

/**
 * Open streams of `kind` from `side` until one is refused, the opener's own
 * cap (`local`) or the peer's stream credit (`peer`) being 1, and report
 * how the refused open ends under `mode`. Every open is bounded: an open
 * that neither settles nor times out reads "pending".
 */
async function openWithoutCredit(
	engine: Engine,
	side: CreditSide,
	limit: "local" | "peer",
	kind: CreditKind,
	mode: CreditMode,
) {
	const cap =
		kind === "bidi" ? "maxStreamsPerSessionBidi" : "maxStreamsPerSessionUni";
	const opener: Record<string, number> = {
		backpressureTimeoutMs: CREDIT_TIMEOUT_MS,
	};
	const peer: Record<string, number> = {};
	(limit === "local" ? opener : peer)[cap] = 1;
	const pair = await rootPair(
		engine,
		side === "server" ? opener : peer,
		side === "client" ? opener : peer,
	);
	try {
		const from: StreamOpener = side === "client" ? pair.client : pair.session;
		const wait = mode !== "no wait";
		const open = () =>
			kind === "bidi"
				? from.createBidirectionalStream({ waitUntilAvailable: wait })
				: from.createUnidirectionalStream({ waitUntilAvailable: wait });
		let opened = 0;
		for (;;) {
			const started = performance.now();
			const attempt = open();
			attempt.catch(() => {});
			if (mode === "wait, then the opener closes") {
				const first = await settledWithin(attempt, 100);
				if (first === "pending") {
					// The opener's own close: a peer's close resets the peer's
					// streams first, which may hand the waiting open a slot.
					from.close();
					const ended = await streamOutcome(() =>
						withTimeout(attempt, WAIT_MS, "open after close"),
					);
					return { openedBeforeRefusal: opened > 0, ended };
				}
			}
			const result = await streamOutcome(() =>
				withTimeout(attempt, CREDIT_TIMEOUT_MS + WAIT_MS, "stream open"),
			);
			const ms = performance.now() - started;
			if ("ok" in result) {
				opened++;
				if (opened > MAX_CREDIT_OPENS) return { neverRefused: opened };
				continue;
			}
			return {
				openedBeforeRefusal: opened > 0,
				refused: result,
				settled:
					mode === "no wait"
						? ms < 250
							? "at once"
							: `after ${Math.round(ms)} ms`
						: ms >= CREDIT_TIMEOUT_MS - 20 && ms < CREDIT_TIMEOUT_MS + 1500
							? "after backpressureTimeoutMs"
							: `after ${Math.round(ms)} ms`,
			};
		}
	} finally {
		await pair.close();
	}
}

const refusedWith = (code: string) => ({
	error: { code, source: "session", streamErrorCode: null },
});

/**
 * The W3C rule for a stream open with no stream available, whether the
 * opener's own per-session cap is reached or the peer gave no stream credit:
 * without `waitUntilAvailable` it rejects at once with E_LIMIT_EXCEEDED; with
 * it, it waits at most backpressureTimeoutMs (E_BACKPRESSURE_TIMEOUT) and
 * ends with E_SESSION_CLOSED when the session closes first. A client's peer
 * credit runs out only against a wasm server (native servers grant no
 * WebTransport stream credit and refuse an over-cap stream after it opens),
 * so that cell is pinned per pair in `cross-engine.test.ts`.
 */
function streamCreditCases(): ParityCase[] {
	const out: ParityCase[] = [];
	const cells: [CreditSide, "local" | "peer"][] = [
		["client", "local"],
		["server", "local"],
		["server", "peer"],
	];
	for (const [side, limit] of cells) {
		for (const kind of ["bidi", "uni"] as const) {
			const what = `${side} ${kind} open ${limit === "local" ? "at its own cap" : "without peer stream credit"}`;
			out.push(
				{
					name: `${what}: rejects at once with E_LIMIT_EXCEEDED`,
					expected: {
						openedBeforeRefusal: true,
						refused: refusedWith("E_LIMIT_EXCEEDED"),
						settled: "at once",
					},
					run: (engine) =>
						openWithoutCredit(engine, side, limit, kind, "no wait"),
				},
				{
					name: `${what}: waitUntilAvailable waits backpressureTimeoutMs, then E_BACKPRESSURE_TIMEOUT`,
					expected: {
						openedBeforeRefusal: true,
						refused: refusedWith("E_BACKPRESSURE_TIMEOUT"),
						settled: "after backpressureTimeoutMs",
					},
					run: (engine) => openWithoutCredit(engine, side, limit, kind, "wait"),
				},
				{
					name: `${what}: closing the session ends a waiting open with E_SESSION_CLOSED`,
					expected: {
						openedBeforeRefusal: true,
						ended: refusedWith("E_SESSION_CLOSED"),
					},
					run: (engine) =>
						openWithoutCredit(
							engine,
							side,
							limit,
							kind,
							"wait, then the opener closes",
						),
				},
			);
		}
	}
	return out;
}

type SessionEnder = "local close" | "peer close" | "server close";

const WAITING_OPENS = 3;
const BEFORE_END = "opened before its side saw the end";

/**
 * `side` holds its one bidi and one uni slot, queues WAITING_OPENS more opens
 * of each kind with `waitUntilAvailable`, then its session ends by `ender`.
 * The slots the session's streams give back as it ends must not hand a
 * waiting open a stream: every one rejects with E_SESSION_CLOSED.
 *
 * When the other side ends the session, its STOP_SENDING for a held stream
 * can reach `side` before its close does. An open that takes that slot while
 * `side` still sees a live session is a real open, so it is left out of
 * `ended`; one handed back after `side` saw the end is reported as "opened".
 */
async function waitingOpensAtSessionEnd(
	engine: Engine,
	side: CreditSide,
	ender: SessionEnder,
) {
	const caps = {
		maxStreamsPerSessionBidi: 1,
		maxStreamsPerSessionUni: 1,
		backpressureTimeoutMs: 20_000,
	};
	const pair = await rootPair(
		engine,
		side === "server" ? caps : {},
		side === "client" ? caps : {},
	);
	try {
		const from = (
			side === "client" ? pair.client : pair.session
		) as StreamOpener & { closed: Promise<unknown> };
		const peer: StreamOpener = side === "client" ? pair.session : pair.client;
		const held = [
			await from.createBidirectionalStream(),
			await from.createUnidirectionalStream(),
		];
		let endSeen = false;
		const sawEnd = () => {
			endSeen = true;
		};
		from.closed.then(sawEnd, sawEnd);
		const whenOpened = () => (endSeen ? "opened" : BEFORE_END);
		const opens: Promise<unknown>[] = [];
		for (let i = 0; i < WAITING_OPENS; i++) {
			opens.push(
				from
					.createBidirectionalStream({ waitUntilAvailable: true })
					.then(whenOpened),
				from
					.createUnidirectionalStream({ waitUntilAvailable: true })
					.then(whenOpened),
			);
		}
		for (const open of opens) open.catch(() => {});
		const whileHeld = await settledWithin(Promise.race(opens), 100);
		if (ender === "local close") {
			endSeen = true;
			from.close();
		} else if (ender === "peer close") peer.close();
		else
			await withTimeout(
				Promise.resolve(pair.closeServer()),
				WAIT_MS,
				"server close",
			);
		const outcomes = await Promise.all(
			opens.map((open) =>
				streamOutcome(() =>
					withTimeout(open, WAIT_MS, "waiting open after session end"),
				),
			),
		);
		const beforeEnd = outcomes.filter(
			(outcome) => "ok" in outcome && outcome.ok === BEFORE_END,
		);
		// One slot of each kind is all a peer's STOP_SENDING can free.
		expect(beforeEnd.length).toBeLessThanOrEqual(held.length);
		const ended = [
			...new Set(
				outcomes
					.filter((outcome) => !beforeEnd.includes(outcome))
					.map((outcome) => JSON.stringify(outcome)),
			),
		].map((outcome) => JSON.parse(outcome) as unknown);
		// Still referenced: a collected native stream gives its slot back.
		expect(held).toHaveLength(2);
		return { whileHeld, settled: outcomes.length, ended };
	} finally {
		await pair.close();
	}
}

const RACE_ROUNDS = 20;

/** Abort a held send stream, W3C or Node, giving its slot back. */
function abortHeld(stream: unknown): void {
	const s = stream as {
		getWriter?: () => WritableStreamDefaultWriter<Uint8Array>;
		destroy?: (error: Error) => void;
	};
	if (s.getWriter)
		s.getWriter()
			.abort(1)
			.catch(() => {});
	else s.destroy?.(new Error("release the slot"));
}

/**
 * `side` holds its one uni slot with opens waiting behind it, aborts the held
 * stream and closes its session up to a few milliseconds later, so a woken
 * open can still be in the addon when `close()` runs. An open may have opened
 * before the close; none may hand back a stream after it.
 */
async function slotFreedAsSessionCloses(engine: Engine, side: CreditSide) {
	const caps = { maxStreamsPerSessionUni: 1, backpressureTimeoutMs: 20_000 };
	const after = new Set<string>();
	for (let round = 0; round < RACE_ROUNDS; round++) {
		const pair = await rootPair(
			engine,
			side === "server" ? caps : {},
			side === "client" ? caps : {},
		);
		try {
			const from: StreamOpener = side === "client" ? pair.client : pair.session;
			const held = await from.createUnidirectionalStream();
			let closed = false;
			const opens = Array.from({ length: 4 }, () =>
				from.createUnidirectionalStream({ waitUntilAvailable: true }).then(
					() => (closed ? "opened after close()" : "opened before close()"),
					(error: { code?: string }) => `rejected ${error.code}`,
				),
			);
			await sleep(20);
			abortHeld(held);
			const spinUntil = performance.now() + (round % 10) * 0.5;
			while (performance.now() < spinUntil) await Promise.resolve();
			closed = true;
			from.close();
			for (const end of await withTimeout(
				Promise.all(opens),
				WAIT_MS,
				"opens after close",
			))
				if (end !== "opened before close()") after.add(end);
		} finally {
			await pair.close();
		}
	}
	return [...after].sort();
}

function waitingOpenAtSessionEndCases(): ParityCase[] {
	const enders: SessionEnder[] = ["local close", "peer close", "server close"];
	return (["client", "server"] as const).flatMap((side): ParityCase[] => [
		...enders.map(
			(ender): ParityCase => ({
				name: `${side} opens waiting for a slot when the session ends by ${ender}: every one rejects with E_SESSION_CLOSED, none opens`,
				expected: {
					whileHeld: "pending",
					settled: WAITING_OPENS * 2,
					ended: [refusedWith("E_SESSION_CLOSED")],
				},
				run: (engine) => waitingOpensAtSessionEnd(engine, side, ender),
			}),
		),
		{
			name: `${side} opens woken by a slot freed as the session closes: none hands back a stream after close(), the rest reject with E_SESSION_CLOSED`,
			expected: ["rejected E_SESSION_CLOSED"],
			run: (engine) => slotFreedAsSessionCloses(engine, side),
		},
	]);
}

const STREAM_IDLE_MS = 100;
/** Comfortably past the threshold, so a stream left alone is idle. */
const PAST_IDLE_MS = 180;
/** Two bidi streams and no uni ones: native reads one total for both kinds,
 * so its cap is the sum (docs/SPEC.md, "Idle streams"). */
const IDLE_CAPS = {
	maxStreamsPerSessionBidi: 2,
	maxStreamsPerSessionUni: 0,
	streamIdleWarningMs: STREAM_IDLE_MS,
};

type LogLine = { level?: unknown; msg?: unknown };
type Snapshotting = { metricsSnapshot(): { streamsIdle?: number } };
type W3CBidi = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
};

/** The idle-stream warnings among `events`, as `{ level, msg }`. */
function idleWarnings(events: LogLine[]): { level: unknown; msg: unknown }[] {
	return events
		.filter(
			(e) =>
				typeof e.msg === "string" && e.msg.startsWith("stream limit reached"),
		)
		.map(({ level, msg }) => ({ level, msg }));
}

/**
 * A root server and a client of `engine`, both logging into `logs`: the
 * client is the engine's own session (`connect()` / `connectWasm()`) for
 * metrics, wrapped in its W3C facade for streams.
 */
async function idlePair(
	engine: Engine,
	serverLimits: Record<string, number>,
	clientLimits: Record<string, number>,
) {
	const serverLogs: LogLine[] = [];
	const clientLogs: LogLine[] = [];
	const accepted: (Snapshotting &
		StreamOpener & {
			incomingBidirectionalStreams: ReadableStream<W3CBidi>;
		})[] = [];
	const cleanup: (() => unknown)[] = [];
	let raw: { metricsSnapshot(): unknown; close(): void };
	let client: ClientTransport;
	if (engine === "native") {
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits: serverLimits,
			log: (e) => serverLogs.push(e),
			onSession: (session) => {
				accepted.push(session as never);
			},
		});
		cleanup.push(() => server.close());
		const session = await withTimeout(
			connectNative(`https://127.0.0.1:${server.address.port}`, {
				tls: { insecureSkipVerify: true },
				limits: clientLimits,
				log: (e) => clientLogs.push(e),
			}),
			WAIT_MS,
			"native connect",
		);
		raw = session;
		client = new WebTransport(session);
	} else {
		if (!wasmModule) throw new Error("wasm pkg unavailable");
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: nextPort(9100, 1000) };
		const server = await createWasmRootServer({
			host: serverAddr.address,
			port: serverAddr.port,
			tls: { allowSelfSigned: true },
			limits: serverLimits,
			log: (e) => serverLogs.push(e as LogLine),
			wasm: wasmModule,
			bind: async () => relay.endpoint(serverAddr),
			onSession: (session) => {
				accepted.push(session as never);
			},
		});
		cleanup.push(() => server.close());
		const addr = { address: "127.0.0.1", port: nextPort(8100, 1000) };
		const { session, manager } = await withTimeout(
			connectWasm(
				wasmModule,
				relay.endpoint(addr),
				"localhost",
				`${addr.address}:${addr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
				{
					certHashBase64: server.certHashBase64,
					limits: clientLimits,
					log: (e) => clientLogs.push(e),
				},
			),
			WAIT_MS,
			"wasm client connect",
		);
		cleanup.unshift(() => manager.close());
		raw = session;
		client = new WasmWebTransport(session);
	}
	cleanup.unshift(() => client.close());
	const close = async () => {
		for (const fn of cleanup)
			await withTimeout(Promise.resolve(fn()), WAIT_MS, "pair close");
	};
	try {
		await withTimeout(client.ready, WAIT_MS, `${engine} client ready`);
		const deadline = Date.now() + WAIT_MS;
		while (accepted.length === 0) {
			if (Date.now() > deadline)
				throw new Error(`${engine}: no server session`);
			await sleep(5);
		}
		// Let the wasm stream-credit capsule land (see rootPair).
		await sleep(50);
	} catch (error) {
		await close();
		throw error;
	}
	const session = accepted[0] as NonNullable<(typeof accepted)[0]>;
	return {
		client,
		raw,
		session,
		incoming: session.incomingBidirectionalStreams.getReader(),
		serverLogs,
		clientLogs,
		close,
	};
}

/** Open a bidi stream on `client` and write one byte so the peer sees it. */
async function openWritten(client: ClientTransport, byte: number) {
	const stream = (await withTimeout(
		client.createBidirectionalStream(),
		WAIT_MS,
		"open",
	)) as W3CBidi;
	const writer = stream.writable.getWriter();
	await withTimeout(writer.write(new Uint8Array([byte])), WAIT_MS, "write");
	return { stream, writer, reader: stream.readable.getReader() };
}

async function acceptNext(
	incoming: Parameters<typeof readWithTimeout<W3CBidi>>[0],
): Promise<W3CBidi> {
	const { value } = await readWithTimeout(incoming, WAIT_MS, "accept");
	if (!value) throw new Error("incoming streams ended");
	return value;
}

const streamsIdle = (s: { metricsSnapshot(): unknown }) =>
	(s.metricsSnapshot() as { streamsIdle?: number }).streamsIdle;

/** The code a refused open failed with, or "opened". */
const refusalCode = (result: Awaited<ReturnType<typeof streamOutcome>>) =>
	"error" in result ? result.error.code : "opened";

/**
 * The server holds two streams the client opened and wrote to. One it never
 * touches goes idle; handing out the second takes the session to its cap, so
 * the session warns once. Reading one and writing the other make them active
 * again; a refused open at the cap later warns no more.
 */
async function serverIdleStreams(engine: Engine) {
	const pair = await idlePair(engine, IDLE_CAPS, {});
	// The client's streams stay referenced to the end: a native client stream
	// the collector takes ends with a FIN, and the server, which reads one
	// chunk ahead, would see it and give the stream's slot back.
	const held: Awaited<ReturnType<typeof openWritten>>[] = [];
	try {
		held.push(await openWritten(pair.client, 1));
		const a = await acceptNext(pair.incoming);
		await sleep(PAST_IDLE_MS);
		const peerWroteOnly = streamsIdle(pair.session);
		const beforeCap = idleWarnings(pair.serverLogs).length;
		held.push(await openWritten(pair.client, 2));
		const b = await acceptNext(pair.incoming);
		const atCap = idleWarnings(pair.serverLogs);
		const justHandedOut = streamsIdle(pair.session);
		await sleep(PAST_IDLE_MS);
		const bothIdle = streamsIdle(pair.session);
		const read = await readWithTimeout(a.readable.getReader(), WAIT_MS, "read");
		const afterRead = streamsIdle(pair.session);
		await withTimeout(
			b.writable.getWriter().write(new Uint8Array([3])),
			WAIT_MS,
			"write",
		);
		const afterWrite = streamsIdle(pair.session);
		await sleep(PAST_IDLE_MS);
		const refused = refusalCode(
			await streamOutcome(() =>
				withTimeout(
					pair.session.createBidirectionalStream(),
					WAIT_MS,
					"open at cap",
				),
			),
		);
		const afterSecondCap = idleWarnings(pair.serverLogs).length;
		pair.session.close();
		const afterClose = streamsIdle(pair.session);
		return {
			metrics: {
				peerWroteOnly,
				justHandedOut,
				bothIdle,
				read: read.value?.[0],
				afterRead,
				afterWrite,
				refused,
				afterClose,
			},
			warnings: { beforeCap, atCap, afterSecondCap },
		};
	} finally {
		for (const stream of held) stream.writer.releaseLock();
		await pair.close();
	}
}

/**
 * The client's side of the same: opening its second stream takes it to its
 * cap while the first is idle; a stream only the peer writes to stays idle.
 */
async function clientIdleStreams(engine: Engine, thresholdMs: number) {
	const pair = await idlePair(
		engine,
		{},
		{
			...IDLE_CAPS,
			streamIdleWarningMs: thresholdMs,
		},
	);
	try {
		const a = await openWritten(pair.client, 1);
		await sleep(PAST_IDLE_MS);
		const oneIdle = streamsIdle(pair.raw);
		const b = await openWritten(pair.client, 2);
		const atCap = idleWarnings(pair.clientLogs);
		const refused = refusalCode(
			await streamOutcome(() =>
				withTimeout(pair.client.createBidirectionalStream(), WAIT_MS, "open"),
			),
		);
		const accepted = await acceptNext(pair.incoming);
		await withTimeout(
			accepted.writable.getWriter().write(new Uint8Array([9])),
			WAIT_MS,
			"peer write",
		);
		await sleep(PAST_IDLE_MS);
		const peerWroteOnly = streamsIdle(pair.raw);
		await withTimeout(b.writer.write(new Uint8Array([4])), WAIT_MS, "write");
		const afterWrite = streamsIdle(pair.raw);
		const read = await readWithTimeout(a.reader, WAIT_MS, "read");
		const afterRead = streamsIdle(pair.raw);
		const warnings = idleWarnings(pair.clientLogs);
		pair.raw.close();
		return {
			metrics: {
				oneIdle,
				refused,
				peerWroteOnly,
				afterWrite,
				read: read.value?.[0],
				afterRead,
				afterClose: streamsIdle(pair.raw),
			},
			warnings: { atCap, all: warnings },
		};
	} finally {
		await pair.close();
	}
}

/**
 * `reader` reads a stream once, then leaves a second read parked past the
 * threshold while the peer stays quiet: a stream waiting on a read is not
 * idle, and neither is one a `pipeTo` is draining. The peer's next byte
 * answers the read; left without a new read past the threshold, the stream
 * is idle.
 */
async function pendingReadIdle(engine: Engine, reader: Side) {
	const limits = { streamIdleWarningMs: STREAM_IDLE_MS };
	const pair = await idlePair(
		engine,
		reader === "server" ? limits : {},
		reader === "client" ? limits : {},
	);
	// Every client stream stays referenced to the end (see serverIdleStreams).
	const held: Awaited<ReturnType<typeof openWritten>>[] = [];
	try {
		const opened = await openWritten(pair.client, 1);
		held.push(opened);
		const accepted = await acceptNext(pair.incoming);
		const peerWriter =
			reader === "server" ? opened.writer : accepted.writable.getWriter();
		if (reader === "client") {
			await withTimeout(peerWriter.write(Uint8Array.of(1)), WAIT_MS, "write");
		}
		const r =
			reader === "server" ? accepted.readable.getReader() : opened.reader;
		const counted = reader === "server" ? pair.session : pair.raw;
		const first = await readWithTimeout(r, WAIT_MS, "first read");
		const pending = readWithTimeout(r, WAIT_MS, "parked read");
		await sleep(PAST_IDLE_MS);
		const parked = streamsIdle(counted);
		await withTimeout(peerWriter.write(Uint8Array.of(2)), WAIT_MS, "write");
		const answered = await pending;
		await sleep(PAST_IDLE_MS);
		const afterAnswered = streamsIdle(counted);
		const piped = await openWritten(pair.client, 3);
		held.push(piped);
		const pipedPeer = await acceptNext(pair.incoming);
		const target =
			reader === "server" ? pipedPeer.readable : piped.stream.readable;
		if (reader === "client") piped.reader.releaseLock();
		const got: number[] = [];
		void target
			.pipeTo(
				new WritableStream<Uint8Array>({ write: (c) => void got.push(...c) }),
			)
			.catch(() => {});
		await sleep(PAST_IDLE_MS);
		const whilePiping = streamsIdle(counted);
		return {
			first: Array.from(first.value ?? []),
			parked,
			answered: Array.from(answered.value ?? []),
			afterAnswered,
			whilePiping,
		};
	} finally {
		for (const stream of held) stream.writer.releaseLock();
		await pair.close();
	}
}

/**
 * A stream the server handed to a read sink is not idle while the sink is
 * attached, however long nothing else touches it. (What closing the sink
 * leaves behind differs: wasm ends the stream, native keeps it open.)
 */
async function sinkAttachedIdle(engine: Engine) {
	const pair = await idlePair(
		engine,
		{ streamIdleWarningMs: STREAM_IDLE_MS },
		{},
	);
	try {
		const writer = (
			(await withTimeout(
				pair.client.createUnidirectionalStream(),
				WAIT_MS,
				"open uni",
			)) as WritableStream<Uint8Array>
		).getWriter();
		await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "write");
		const incoming = (
			pair.session as unknown as {
				incomingUnidirectionalStreams: ReadableStream<
					ReadableStream<Uint8Array>
				>;
			}
		).incomingUnidirectionalStreams.getReader();
		const next = await readWithTimeout(incoming, WAIT_MS, "accept uni");
		if (!next.value) throw new Error("incoming uni streams ended");
		const sink = (
			next.value as unknown as {
				openReadSink(): { close(): Promise<void> };
			}
		).openReadSink();
		await sleep(PAST_IDLE_MS);
		const attached = streamsIdle(pair.session);
		await withTimeout(sink.close(), WAIT_MS, "sink close");
		return { attached };
	} finally {
		await pair.close();
	}
}

const idleMessage = (count: number) =>
	`stream limit reached with ${count === 1 ? "1 idle stream" : `${count} idle streams`} (no application activity for ${STREAM_IDLE_MS} ms or more): a stream dropped without close() or cancel() keeps its slot until the stream ends or the session closes (or, for some native streams, until garbage collection)`;

/**
 * A `/portable` server at a one-stream cap, with `debug`, a `log` that
 * throws after recording, holds an idle stream and then has its own open
 * refused: one warning, with the session and peer named, and the session
 * keeps working after the callback threw.
 */
async function portableIdleWarning(engine: Engine) {
	const events: Record<string, unknown>[] = [];
	return withRig(
		engine,
		{
			limits: {
				maxStreamsPerSessionBidi: 1,
				streamIdleWarningMs: STREAM_IDLE_MS,
			},
			debug: true,
			log: (event) => {
				events.push(event as Record<string, unknown>);
				if (String(event.msg).startsWith("stream limit reached")) {
					throw new Error("log callback failed on purpose");
				}
			},
		},
		async (rig) => {
			const client = await rig.open();
			const opened = await openWritten(client, 1);
			const session = await rig.session();
			const accepted = await acceptNext(
				session.incomingBidirectionalStreams.getReader() as never,
			);
			await sleep(PAST_IDLE_MS);
			const refused = refusalCode(
				await streamOutcome(() =>
					withTimeout(session.createBidirectionalStream(), WAIT_MS, "open"),
				),
			);
			const warnings = events.filter((e) =>
				String(e.msg).startsWith("stream limit reached"),
			);
			await withTimeout(
				accepted.writable.getWriter().write(new Uint8Array([5])),
				WAIT_MS,
				"write after the callback threw",
			);
			const echoed = await readWithTimeout(opened.reader, WAIT_MS, "read");
			return {
				refused,
				warnings: warnings.map((e) => ({
					level: e.level,
					msg: e.msg,
					sessionId: e.sessionId === session.id,
					peer: typeof e.peerIp === "string" && typeof e.peerPort === "number",
				})),
				echoed: echoed.value?.[0],
			};
		},
	);
}

function streamIdleCases(): ParityCase[] {
	return [
		{
			name: "a server session that reaches its stream cap with an idle stream logs one warning",
			expected: {
				beforeCap: 0,
				atCap: [{ level: "warn", msg: idleMessage(1) }],
				afterSecondCap: 1,
			},
			run: async (engine) => (await serverIdleStreams(engine)).warnings,
		},
		{
			name: "a client session that reaches its stream cap with an idle stream logs one warning",
			expected: {
				atCap: [{ level: "warn", msg: idleMessage(1) }],
				all: [{ level: "warn", msg: idleMessage(1) }],
			},
			run: async (engine) =>
				(await clientIdleStreams(engine, STREAM_IDLE_MS)).warnings,
		},
		{
			name: "a /portable server's log gets the idle-stream warning, with debug fields, and survives a throwing callback",
			expected: {
				refused: "E_LIMIT_EXCEEDED",
				warnings: [
					{ level: "warn", msg: idleMessage(1), sessionId: true, peer: true },
				],
				echoed: 5,
			},
			run: portableIdleWarning,
		},
		{
			name: "streamIdleWarningMs 0 logs no idle-stream warning",
			expected: { atCap: [], all: [] },
			run: async (engine) => (await clientIdleStreams(engine, 0)).warnings,
		},
		{
			name: "streamsIdle on a server session counts the streams it holds and has not used for streamIdleWarningMs",
			expected: {
				peerWroteOnly: 1,
				justHandedOut: 1,
				bothIdle: 2,
				read: 1,
				afterRead: 1,
				afterWrite: 0,
				refused: "E_LIMIT_EXCEEDED",
				afterClose: 0,
			},
			run: async (engine) => (await serverIdleStreams(engine)).metrics,
		},
		{
			name: "streamsIdle on a client session counts the streams it holds and has not used for streamIdleWarningMs",
			expected: {
				oneIdle: 1,
				refused: "E_LIMIT_EXCEEDED",
				peerWroteOnly: 2,
				afterWrite: 1,
				read: 9,
				afterRead: 0,
				afterClose: 0,
			},
			run: async (engine) =>
				(await clientIdleStreams(engine, STREAM_IDLE_MS)).metrics,
		},
		...(["server", "client"] as const).map(
			(reader): ParityCase => ({
				name: `a stream the ${reader} waits on with a read, or drains with pipeTo, is not idle however long it waits; once the read is answered and the threshold passes without a new one, it is`,
				expected: {
					first: [1],
					parked: 0,
					answered: [2],
					afterAnswered: 1,
					whilePiping: 1,
				},
				run: (engine) => pendingReadIdle(engine, reader),
			}),
		),
		{
			name: "a stream attached to a read sink is not idle while the sink is attached",
			expected: { attached: 0 },
			run: sinkAttachedIdle,
		},
		{
			name: "streamIdleWarningMs 0 reads streamsIdle as 0",
			expected: {
				oneIdle: 0,
				refused: "E_LIMIT_EXCEEDED",
				peerWroteOnly: 0,
				afterWrite: 0,
				read: 9,
				afterRead: 0,
				afterClose: 0,
			},
			run: async (engine) => (await clientIdleStreams(engine, 0)).metrics,
		},
		{
			name: "a /portable session reports streamsIdle, 0 under the default threshold",
			expected: {
				threshold: {
					keys: [
						"datagramsIn",
						"datagramsOut",
						"queuedBytes",
						"streamsActive",
						"streamsIdle",
					],
					held: 1,
					afterClose: 0,
				},
				default: {
					keys: [
						"datagramsIn",
						"datagramsOut",
						"queuedBytes",
						"streamsActive",
						"streamsIdle",
					],
					held: 0,
					afterClose: 0,
				},
			},
			run: async (engine) => ({
				threshold: await portableIdleMetric(engine, {
					streamIdleWarningMs: STREAM_IDLE_MS,
				}),
				default: await portableIdleMetric(engine),
			}),
		},
		{
			name: "limits.streamIdleWarningMs is validated through the shared limit ranges",
			expected: {
				"a string":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be a finite number, got 100",
				null: "E_INVALID_ARGUMENT: limits.streamIdleWarningMs must not be null",
				NaN: "E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be a finite number, got NaN",
				"a negative value":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be an integer >= 0, got -1",
				"a fraction":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be an integer >= 0, got 2.5",
				"2^31":
					"E_INVALID_ARGUMENT: limits.streamIdleWarningMs must be <= 2147483647, got 2147483648",
				"0": "accepted",
				"2^31 - 1": "accepted",
				misspelt:
					'E_INVALID_ARGUMENT: unknown option "limits.streamIdleWarning"',
			},
			async run(engine) {
				const out: Record<string, string> = {};
				const render = (o: Outcome) =>
					"error" in o ? o.error.message : "accepted";
				for (const [name, value] of IDLE_LIMIT_VALUES) {
					out[name] = render(
						await serverLimitsOutcome(engine, { streamIdleWarningMs: value }),
					);
				}
				out.misspelt = render(
					await serverLimitsOutcome(engine, { streamIdleWarning: 100 }),
				);
				return out;
			},
		},
	];
}

const IDLE_LIMIT_VALUES: [string, unknown][] = [
	["a string", "100"],
	["null", null],
	["NaN", Number.NaN],
	["a negative value", -1],
	["a fraction", 2.5],
	["2^31", 2 ** 31],
	["0", 0],
	["2^31 - 1", 2 ** 31 - 1],
];

/** How `limits` fares on the engine's server options. */
async function serverLimitsOutcome(
	engine: Engine,
	limits: Record<string, unknown>,
) {
	return outcome(async () => {
		if (engine === "wasm") {
			normalizeWasmEndpointOptions({ limits } as never);
			return;
		}
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits: limits as never,
			onSession: () => {},
		});
		await withTimeout(server.close(), WAIT_MS, "server close");
	});
}

/** A `/portable` session's `metricsSnapshot()` around one stream it never touches. */
async function portableIdleMetric(
	engine: Engine,
	limits?: { streamIdleWarningMs: number },
) {
	return withRig(engine, limits ? { limits } : {}, async (rig) => {
		const client = await rig.open();
		await openWritten(client, 1);
		const session = await rig.session();
		const incoming = session.incomingBidirectionalStreams.getReader();
		await acceptNext(incoming as never);
		await sleep(PAST_IDLE_MS);
		const held = session.metricsSnapshot();
		session.close();
		return {
			keys: Object.keys(held).sort(),
			held: held.streamsIdle,
			afterClose: session.metricsSnapshot().streamsIdle,
		};
	});
}

/**
 * SPEC's `CommonSession` members on the engine's own client session and on the
 * server's session, and the server's `draining` after the client drains.
 */
async function sessionMembers(engine: Engine) {
	const pair = await rootPair(engine, {}, {}, true);
	try {
		const client = pair.client as unknown as Record<string, unknown> & {
			drain(): unknown;
		};
		const server = pair.session as unknown as Record<string, unknown>;
		const read = (session: Record<string, unknown>) => ({
			id:
				typeof session.id === "string" && session.id.length > 0
					? "non-empty string"
					: session.id,
			peer: typeof session.peer,
			has0Rtt: session.has0Rtt,
			accepted0Rtt: session.accepted0Rtt,
			handshakeConfirmed: session.handshakeConfirmed,
			ready: session.ready instanceof Promise,
			closed: session.closed instanceof Promise,
			draining: session.draining instanceof Promise,
		});
		const out: Record<string, unknown> = {
			client: read(client),
			server: read(server),
		};
		client.drain();
		out.serverDraining = await withTimeout(
			(server.draining as Promise<void>).then(() => "resolved"),
			WAIT_MS,
			"server draining",
		);
		return out;
	} finally {
		await pair.close();
	}
}

/**
 * The 0-RTT members of a server session read for the first time after the
 * session ended, client and server: they keep what they said while it was
 * open (without 0-RTT: false, false, true).
 */
async function sessionMembersAfterEnd(engine: Engine) {
	const pair = await rootPair(engine, {}, {}, true);
	try {
		const client = pair.client as unknown as Record<string, unknown> & {
			close(): unknown;
			closed: Promise<unknown>;
		};
		const server = pair.session as unknown as Record<string, unknown> & {
			closed: Promise<unknown>;
		};
		client.close();
		await withTimeout(client.closed, WAIT_MS, "client closed");
		await withTimeout(server.closed, WAIT_MS, "server closed");
		const read = (session: Record<string, unknown>) => ({
			has0Rtt: session.has0Rtt,
			accepted0Rtt: session.accepted0Rtt,
			handshakeConfirmed: session.handshakeConfirmed,
		});
		return { client: read(client), server: read(server) };
	} finally {
		await pair.close();
	}
}

const cases: ParityCase[] = [
	...streamCreditCases(),
	...streamIdleCases(),
	...waitingOpenAtSessionEndCases(),
	{
		name: "the client and server sessions carry every CommonSession member, and a client drain() resolves the server session's draining",
		run: sessionMembers,
		expected: {
			...Object.fromEntries(
				["client", "server"].map((side) => [
					side,
					{
						id: "non-empty string",
						peer: "object",
						has0Rtt: false,
						accepted0Rtt: false,
						handshakeConfirmed: true,
						ready: true,
						closed: true,
						draining: true,
					},
				]),
			),
			serverDraining: "resolved",
		},
	},
	{
		name: "the 0-RTT members of client and server sessions read first after the session ended keep their values",
		run: sessionMembersAfterEnd,
		expected: Object.fromEntries(
			["client", "server"].map((side) => [
				side,
				{ has0Rtt: false, accepted0Rtt: false, handshakeConfirmed: true },
			]),
		),
	},
	{
		name: "a server congestionControl outside the three W3C values is refused the same way",
		async run(engine) {
			const out: Record<string, Outcome> = {};
			for (const value of [5, true, {}, [], "bbr", "throughput"]) {
				out[JSON.stringify(value)] = await rootServerWith(engine, {
					congestionControl: value,
				});
			}
			return out;
		},
		expected: {
			...Object.fromEntries(
				[5, true, {}, [], "bbr"].map((value) => [
					JSON.stringify(value),
					{
						error: {
							code: "E_INVALID_ARGUMENT",
							message: `E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${String(value)}"`,
						},
					},
				]),
			),
			'"throughput"': { ok: "accepted" },
		},
	},
	{
		name: "a server option set to null is refused naming it, never read as omitted",
		async run(engine) {
			const out: Record<string, Outcome> = {};
			for (const [path, extra] of NULL_SERVER_OPTIONS) {
				out[path] = await rootServerWith(engine, extra);
			}
			return out;
		},
		expected: Object.fromEntries(
			NULL_SERVER_OPTIONS.map(([path]) => [
				path,
				{
					error: {
						code: "E_INVALID_ARGUMENT",
						message: `E_INVALID_ARGUMENT: ${path} must not be null`,
					},
				},
			]),
		),
	},
	{
		name: "a facade wrapping a session refuses a non-boolean strictW3CErrors",
		run: (engine) =>
			withRig(engine, {}, async (rig) => {
				const refused: Record<string, Outcome> = {};
				for (const value of [1, "yes", null]) {
					refused[String(value)] = await outcome(async () => {
						await rig.wrapSession({ strictW3CErrors: value });
						return "wrapped";
					});
				}
				return refused;
			}),
		expected: Object.fromEntries(
			["1", "yes", "null"].map((key) => [
				key,
				{
					error: {
						code: "E_INVALID_ARGUMENT",
						message: "E_INVALID_ARGUMENT: strictW3CErrors must be a boolean",
					},
				},
			]),
		),
	},
	{
		name: "a facade wrapping a session refuses connect-time options and reports the session's own congestion control",
		run: (engine) =>
			withRig(engine, {}, async (rig) => {
				const refused: Record<string, Outcome> = {};
				for (const [key, value] of CONNECT_TIME_OPTIONS) {
					refused[key] = await outcome(async () => {
						await rig.wrapSession({ [key]: value });
						return "wrapped";
					});
				}
				const wrapped = await rig.wrapSession({
					strictW3CErrors: false,
					datagramsReadableType: "bytes",
					notAnOption: 1,
				});
				return {
					refused,
					congestionControl: wrapped.congestionControl,
				};
			}),
		expected: {
			refused: Object.fromEntries(
				CONNECT_TIME_OPTIONS.map(([key]) => [
					key,
					{
						error: {
							code: "E_INVALID_ARGUMENT",
							message: `E_INVALID_ARGUMENT: ${key} cannot apply to an existing session; pass it when connecting`,
						},
					},
				]),
			),
			congestionControl: "throughput",
		},
	},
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
	{
		name: "idle timeout: a server session reports 3990 and its incoming streams end",
		expected: {
			closed: { ok: { code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" } },
			incoming: { ok: { done: true } },
		},
		async run(engine) {
			return (await idleOut(engine)).server;
		},
	},
	{
		name: "idle timeout: a client reports 3990 and its incoming streams error",
		expected: {
			closed: { ok: { closeCode: 3990, reason: "E_SESSION_IDLE_TIMEOUT" } },
			incoming: {
				error: {
					code: "E_SESSION_IDLE_TIMEOUT",
					message: "E_SESSION_IDLE_TIMEOUT",
				},
			},
		},
		async run(engine) {
			return (await idleOut(engine)).client;
		},
	},
	{
		name: "a server's idle timeout closes a healthy but quiet session with 3990 on both ends",
		expected: {
			server: { ok: { code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" } },
			client: { ok: { closeCode: 3990, reason: "E_SESSION_IDLE_TIMEOUT" } },
		},
		async run(engine) {
			// The client keeps its default 60 s idle timeout, so only its slow
			// keep-alives cross the open path; a server sends none of its own.
			const pair = await rootPair(
				engine,
				{ idleTimeoutMs: 1500, handshakeTimeoutMs: 1000 },
				{},
			);
			try {
				const session = pair.session as unknown as {
					closed: Promise<{ code?: number; reason?: string }>;
				};
				return {
					server: await outcome(async () => {
						const info = await withTimeout(session.closed, WAIT_MS, "server");
						return { code: info.code, reason: info.reason };
					}),
					client: await outcome(async () => {
						const info = await withTimeout(
							pair.client.closed,
							WAIT_MS,
							"client",
						);
						return { closeCode: info.closeCode, reason: info.reason };
					}),
				};
			} finally {
				await pair.close();
			}
		},
	},
	{
		name: "a connect beyond maxSessions fails with E_LIMIT_EXCEEDED and the first session stays open",
		expected: { second: "E_LIMIT_EXCEEDED", first: "pending" },
		run: overSessionCap,
	},
	{
		name: "a closed session gives its maxSessions slot back at once",
		expected: { readmittedWithin2s: true },
		run: (engine) =>
			overSessionCap(
				engine,
				{ limits: { maxSessions: 2 } },
				slotAfterSessionClose,
			),
	},
	{
		name: "a connect over the handshake rate fails with E_RATE_LIMITED and the first session stays open",
		expected: { second: "E_RATE_LIMITED", first: "pending" },
		run: (engine) =>
			overSessionCap(engine, {
				rateLimits: { handshakesPerSec: 1, handshakesBurst: 1 },
			}),
	},
	{
		name: "a client counts every inbound datagram it drops in getStats().datagrams.droppedIncoming",
		expected: { accounted: 30, someDropped: true, someDelivered: true },
		run: clientDatagramDrops,
	},
	{
		name: "peer streams the server application has not taken are charged to no queue",
		expected: { charged: { session: 0, global: 0 }, read: 700, held: 2 },
		run: unacceptedPeerStreams,
	},
	{
		name: "a server handshake that runs out of handshakeTimeoutMs counts in limitExceededCount",
		expected: {
			inFlightWhileWaiting: 1,
			inFlightAfter: 0,
			limitExceededCount: 1,
		},
		run: stalledHandshake,
	},
	{
		name: "a closed root server keeps its cumulative counters and its TLS snapshot",
		expected: (() => {
			const counters = {
				limitExceededCount: 1,
				rateLimitedCount: 1,
				defaultCertSelections: 3,
				sniCertSelections: 0,
				unknownSniRejectedCount: 0,
				datagramsDropped: 1,
				datagramsDroppedTooLarge: 1,
				datagramsDroppedTransportBuffer: 0,
			};
			const tls = { sniServerNames: [], unknownSniPolicy: "default" };
			return {
				refusals: ["E_LIMIT_EXCEEDED", "E_RATE_LIMITED"],
				before: { counters, tls },
				after: {
					counters,
					gauges: {
						sessionsActive: 0,
						handshakesInFlight: 0,
						streamsActive: 0,
						queuedBytesGlobal: 0,
					},
					tls: { ok: tls },
				},
			};
		})(),
		run: (engine) =>
			overSessionCap(
				engine,
				{
					limits: { maxSessions: 1, maxDatagramSize: 500 },
					rateLimits: { handshakesPerSec: 1, handshakesBurst: 2 },
				},
				countersAcrossServerClose,
			),
	},
	{
		name: "an inbound datagram over the server's maxDatagramSize is dropped and counted in datagramsDropped and datagramsDroppedTooLarge",
		expected: { delivered: [500], drops: { dropped: 2, tooLarge: 2 } },
		run: inboundOversizeDatagrams,
	},
	...(["server", "client"] as const).map(
		(sender): ParityCase => ({
			name: `BYOB readers on a stream the ${sender} opened: exact, short and cross-chunk reads, and a cancel with code 41`,
			expected: {
				exact: [1, 2, 3, 4],
				short: [5, 6, 7, 8, 9, 10],
				across: [[11, 12, 13, 14, 15, 16, 17, 18], [19, 20], "done"],
				afterCancel: {
					error: {
						code: "E_STOP_SENDING",
						source: "stream",
						streamErrorCode: 41,
					},
				},
			},
			run: (engine) => byobReads(engine, sender),
		}),
	),
	...LOG_SCENARIOS.map(
		(scenario): ParityCase => ({
			name: `a root client's log gets the same events after ${scenario}`,
			...(scenario === "a server shutdown"
				? {
						knownDivergence:
							'wasm server.close() sends code 0 "endpoint closed", not 3993 E_SERVER_CLOSING (PARITY_MATRIX, Session shutdown on the wire); test/wasm-client-log.test.ts pins the wasm client against a native server',
					}
				: {}),
			expected: LOG_EXPECTED[scenario],
			run: (engine) => clientLogSequence(engine, scenario),
		}),
	),
	...(
		["root server", "portable server", "W3C client", "root client"] as const
	).map(
		(role): ParityCase => ({
			name: `a write made right after the ${role} calls close() fails with E_SESSION_CLOSED`,
			expected: role.endsWith("server")
				? {
						before: {
							bidi: { ok: "undefined" },
							uni: { ok: "undefined" },
							accepted: { ok: "undefined" },
						},
						after: {
							bidi: "E_SESSION_CLOSED",
							uni: "E_SESSION_CLOSED",
							accepted: "E_SESSION_CLOSED",
						},
					}
				: {
						before: { bidi: { ok: "undefined" }, uni: { ok: "undefined" } },
						after: { bidi: "E_SESSION_CLOSED", uni: "E_SESSION_CLOSED" },
					},
			run: (engine) => writeRightAfterClose(engine, role),
		}),
	),
	...(["root server", "portable server"] as const).map(
		(role): ParityCase => ({
			name: `a write on an accepted stream in the same tick as the ${role}'s close() fails with E_SESSION_CLOSED and the client's read fails with E_SESSION_CLOSED`,
			expected: { write: "E_SESSION_CLOSED", clientRead: "E_SESSION_CLOSED" },
			run: (engine) => acceptedWriteInCloseTick(engine, role),
		}),
	),
	...(["server", "client"] as const).flatMap((reader) =>
		(["reader", "writer"] as const).map(
			(closer): ParityCase => ({
				name: `a chunk a ${reader} read ahead is discarded when the ${closer} closes the session`,
				expected: [1000, "E_SESSION_CLOSED"],
				run: (engine) => readAheadDiscardedAtSessionEnd(engine, reader, closer),
			}),
		),
	),
	{
		name: "a chunk a client read ahead shows in its session's queuedBytes",
		expected: { first: 1000, readAhead: "charged" },
		run: clientReadAheadCharged,
	},
	...(["default", "byob"] as const).flatMap((mode) =>
		[2, 5].map(
			(count): ParityCase => ({
				name: `${count} concurrent ${mode} reads on a client's bytes datagram readable each get their own datagram, in order`,
				expected: Array.from({ length: count }, (_, i) => ({ ok: [i + 1] })),
				run: (engine) => concurrentDatagramReads(engine, mode, count),
			}),
		),
	),
	...[262_144, 1_000_000].map(
		(size): ParityCase => ({
			name: `two client streams each with one ${size}-byte write made before the server accepts complete`,
			expected: {
				writes: [{ ok: "undefined" }, { ok: "undefined" }],
				reads: [{ ok: size }, { ok: size }],
			},
			run: (engine) => parkedWritesComplete(engine, 2, size),
		}),
	),
	...(["default", "byob"] as const).flatMap((mode) =>
		(["client", "server"] as const).map(
			(closer): ParityCase => ({
				name: `a ${mode} read pending on a client's bytes datagram readable settles done when the ${closer} closes the session`,
				expected: true,
				run: (engine) => pendingDatagramReadAtSessionEnd(engine, mode, closer),
			}),
		),
	),
	...(["server", "client"] as const).flatMap((reader) =>
		(["default", "byob"] as const).flatMap((mode) =>
			[2, 5].map(
				(count): ParityCase => ({
					name: `${count} concurrent ${mode} reads on a stream the ${reader} accepted each get their own chunk, in order`,
					expected: [
						[0],
						...Array.from({ length: count }, (_, i) => ({ ok: [i + 1] })),
					],
					run: (engine) => concurrentReads(engine, reader, mode, count),
				}),
			),
		),
	),
	...(["server", "client"] as const).map(
		(reader): ParityCase => ({
			name: `a ${reader} that pauses after every read still gets every byte of a 1 MiB uni stream, then FIN`,
			expected: { read: { ok: 1024 * 1024 }, written: { ok: "undefined" } },
			run: (engine) => slowReaderGetsEverything(engine, reader, 1024 * 1024),
		}),
	),
	...[false, true].map(
		(strict): ParityCase => ({
			name: `every facade failure carries its E_* code and, with strictW3CErrors ${strict ? "on" : "off"}, the name SPEC's mapping table gives that code`,
			expected: expectedFacadeErrorShapes(strict),
			run: (engine) => facadeErrorShapes(engine, strict),
		}),
	),
	...sessionEndCases(),
	...peerStreamControlCases(),
	...datagramBudgetCases(),
	...tlsArgumentCases(),
	{
		name: "a server-created bidi stream: writer.close() resolves while the peer's half is open",
		expected: { close: "settled", peerDone: true, read: [5] },
		run: createdStreamClose,
	},
	{
		name: "a server-created stream's abort and cancel put their code on the wire",
		run: createdStreamCodes,
	},
	{
		name: "a server-created bidi stream: cancelling the readable leaves the writable usable",
		expected: { write: { ok: "undefined" }, peerRead: [3] },
		run: (engine) => createdStreamHalves(engine, "readable"),
	},
	{
		name: "a server-created bidi stream: aborting the writable leaves the readable usable",
		expected: { peerWrite: { ok: "undefined" }, read: { ok: [3] } },
		run: (engine) => createdStreamHalves(engine, "writable"),
	},
	{
		name: "a server-created stream takes BufferSource chunks and refuses a string",
		expected: {
			arrayBuffer: { ok: "undefined" },
			typedArray: { ok: "undefined" },
			received: [2, 3, 4],
			string: { errorName: "TypeError" },
		},
		run: createdStreamChunkTypes,
	},
	{
		name: "a server-created stream that refused a chunk sent nothing: no reset, the readable still delivers",
		expected: { refused: "TypeError", peerRead: "pending", read: [4] },
		run: createdStreamAfterRefusedChunk,
	},
	{
		name: "waitUntilAvailable: a server-created stream opens once a slot frees",
		expected: { whileOpen: "pending", afterRelease: { ok: true } },
		run: createdStreamWaitsForSlot,
	},
	...(["server", "client"] as const).map(
		(closer): ParityCase => ({
			name: `${closer} closes the session: server-created streams fail with E_SESSION_CLOSED`,
			expected: {
				read: SESSION_CLOSED,
				write: SESSION_CLOSED,
				uniWrite: SESSION_CLOSED,
			},
			run: (engine) => createdStreamsAtSessionEnd(engine, closer),
		}),
	),
	...(["server", "client"] as const).map(
		(closer): ParityCase => ({
			name: `${closer} closes the session: client streams with no read pending fail every write, close and read with E_SESSION_CLOSED`,
			expected: {
				acceptedBidi: IDLE_BIDI_AT_SESSION_END,
				acceptedUni: IDLE_STREAM_AT_SESSION_END,
				unacceptedBidi: IDLE_BIDI_AT_SESSION_END,
				unacceptedUni: IDLE_STREAM_AT_SESSION_END,
				closedFirstBidi: {
					close: SESSION_CLOSED,
					write: SESSION_CLOSED,
					read: SESSION_CLOSED,
				},
				closedFirstUni: { close: SESSION_CLOSED, write: SESSION_CLOSED },
			},
			run: (engine) => idleClientStreamsAtSessionEnd(engine, closer),
		}),
	),
	...(["server", "client"] as const).flatMap((sender) =>
		(["bidi", "uni"] as const).flatMap((kind) =>
			[true, false].map(
				(fin): ParityCase => ({
					name: `bytes the ${sender} sent on a ${kind} stream${fin ? " with its FIN" : ""} and the peer had not read when the ${sender} closed the session are discarded: the peer's read fails with E_SESSION_CLOSED`,
					expected: { bytes: 0, end: SESSION_CLOSED },
					run: (engine) => unreadBytesAtSessionEnd(engine, sender, kind, fin),
				}),
			),
		),
	),
	...(["server", "client"] as const).map(
		(sender): ParityCase => ({
			name: `a FIN the ${sender} sent after the peer read every byte, before closing the session, ends the peer's readable cleanly`,
			expected: { first: 100, end: { ok: "FIN" } },
			run: (engine) => finAfterLastReadAtSessionEnd(engine, sender),
		}),
	),
	...(["server", "client"] as const).flatMap((sender) =>
		(["bidi", "uni"] as const).flatMap((kind) => [
			{
				name: `a ${kind} stream the ${sender} finished just before closing the session reaches a waiting reader whole, ending cleanly`,
				expected: { bytes: WAITED_BYTES, end: { ok: "FIN" } },
				run: (engine: Engine) =>
					waitingReaderAtSessionEnd(engine, sender, kind, true),
			},
			{
				name: `a ${kind} stream the ${sender} left unfinished when it closed the session fails a waiting reader with E_SESSION_CLOSED, never a clean end`,
				expected: { end: SESSION_CLOSED },
				run: (engine: Engine) =>
					waitingReaderAtSessionEnd(engine, sender, kind, false),
			},
		]),
	),
	{
		name: "a peer stream over the server's stream cap is refused with STOP_SENDING code 0",
		expected: {
			error: { code: "E_STOP_SENDING", source: "stream", streamErrorCode: 0 },
		},
		run: overCapPeerStream,
	},
	{
		name: "a session takes 150 concurrent peer bidi streams under the default cap of 200",
		expected: { opened: { ok: 150 }, accepted: 150 },
		run: manyConcurrentPeerStreams,
	},
	{
		name: "a server writer whose peer never reads: writes complete, then one waits backpressureTimeoutMs and fails with E_BACKPRESSURE_TIMEOUT",
		expected: {
			refused: {
				error: {
					code: "E_BACKPRESSURE_TIMEOUT",
					source: "session",
					streamErrorCode: null,
				},
			},
			waitedTheTimeout: true,
			withinBudget: true,
		},
		run: writerAgainstStalledPeer,
	},
];

/**
 * The server writes 16 KiB chunks on a stream the client never reads. What
 * the writes may buffer is bounded by the stream budget and the peer's stream
 * window, both derived from `maxQueuedBytesPerStream` (256 KiB each by
 * default), and the write that does not fit fails after the timeout.
 */
async function writerAgainstStalledPeer(engine: Engine) {
	const timeoutMs = 500;
	return withRig(
		engine,
		{ limits: { backpressureTimeoutMs: timeoutMs } },
		async (rig) => {
			const client = await rig.open();
			const session = await rig.session();
			const stream = await session.createBidirectionalStream();
			const writer = stream.writable.getWriter();
			const chunk = new Uint8Array(16 * 1024);
			let written = 0;
			let started = 0;
			const refused = await streamOutcome(async () => {
				for (let i = 0; i < 1000; i++) {
					started = Date.now();
					await withTimeout(writer.write(chunk), WAIT_MS, "write");
					written += chunk.length;
				}
				return "never refused";
			});
			const waited = Date.now() - started;
			void client;
			return {
				refused,
				waitedTheTimeout: waited >= timeoutMs - 50 && waited < timeoutMs + 1500,
				withinBudget: written <= 2 * 256 * 1024 + chunk.length,
			};
		},
	);
}

/**
 * The client opens 150 bidi streams and keeps them all open: QUIC must not
 * stop it below the session's stream cap (wasm's QUIC limit was quinn's
 * default of 100 per connection until 1.0.0).
 */
async function manyConcurrentPeerStreams(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.open();
		const session = await rig.session();
		const incoming = session.incomingBidirectionalStreams.getReader();
		const opened = await outcome(async () => {
			const writers = [];
			for (let i = 0; i < 150; i++) {
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					WAIT_MS,
					`open ${i}`,
				);
				const writer = stream.writable.getWriter();
				await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "write");
				writers.push(writer);
			}
			return writers.length;
		});
		let accepted = 0;
		while (accepted < 150) {
			const next = await outcome(() =>
				readWithTimeout(incoming, 1000, "accept"),
			);
			if ("error" in next || (next.ok as { done: boolean }).done) break;
			accepted++;
		}
		return { opened, accepted };
	});
}

/**
 * A wasm peer resets its sending half with code 42 (RESET_STREAM alone) on a
 * stream to a native end on `side`: the native read, two writes after it, and
 * the first byte the wasm peer then receives.
 */
async function nativeAfterWasmPeerReset(side: Side) {
	const wasm = wasmModule;
	if (!wasm) throw new Error("wasm pkg unavailable");
	const cert = JSON.parse(
		wasm.wt_generate_cert("localhost", 14, Math.floor(Date.now() / 1000) - 60),
	) as { certPem: string; keyPem: string; hashBase64: string };
	const cleanup: (() => unknown)[] = [];
	let accepted: (s: PortableServerSession) => void = () => {};
	const nextSession = new Promise<PortableServerSession>((r) => {
		accepted = r;
	});
	try {
		let client: ClientTransport;
		if (side === "server") {
			const server = await createServer({
				backend: "native",
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: accepted,
			});
			cleanup.push(() => withTimeout(server.close(), WAIT_MS, "server close"));
			const udp = await BunUdpTransport.connect(
				"127.0.0.1",
				server.address.port,
			);
			cleanup.push(() => udp.close());
			const { session, manager } = await withTimeout(
				connectWasm(
					wasm,
					udp,
					"localhost",
					"127.0.0.1:0",
					`127.0.0.1:${server.address.port}`,
					{ certHashBase64: cert.hashBase64 },
				),
				WAIT_MS,
				"wasm client connect",
			);
			cleanup.push(() => manager.close());
			client = new WasmWebTransport(session);
		} else {
			const udp = await BunUdpTransport.bind("127.0.0.1", 0);
			const port = udp.localPort as number;
			const server = await createServer({
				backend: "wasm",
				host: "127.0.0.1",
				port,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				wasmModule: wasm,
				wasmBind: async () => udp,
				onSession: accepted,
			});
			cleanup.push(() => withTimeout(server.close(), WAIT_MS, "server close"));
			client = new WebTransport(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
			});
			cleanup.push(() => client.close());
		}
		await withTimeout(client.ready, WAIT_MS, "client ready");
		const session = await withTimeout(nextSession, WAIT_MS, "server session");
		const pair = await openStreamPair(
			{
				engine: side === "server" ? "native" : "wasm",
				server: null as unknown as PortableServer,
				session: async () => session,
				open: async () => client,
				openCuttable: () => Promise.reject(new Error("unused")),
				wrapSession: () => Promise.reject(new Error("unused")),
				openRoot: () => Promise.reject(new Error("unused")),
				close: async () => {},
			},
			side,
		);
		await withTimeout(pair.peer.writer.abort(42), WAIT_MS, "peer abort");
		const read = await streamOutcome(() =>
			readWithTimeout(pair.local.reader, WAIT_MS, "read after reset"),
		);
		const write = await writeOutcome(pair.local.writer);
		await sleep(100);
		const writeAgain = await writeOutcome(pair.local.writer);
		const peerRead = await streamOutcome(async () => {
			const r = await readWithTimeout(pair.peer.reader, WAIT_MS, "peer read");
			return r.value?.[0];
		});
		return { read, write, writeAgain, peerRead };
	} finally {
		for (const fn of cleanup.reverse()) await fn();
	}
}

/**
 * Across engines: a reset from a wasm peer ends only the native end's
 * readable, and what the native end writes afterwards reaches the peer.
 */
describe.skipIf(!wasmAvailable)("native end with a wasm peer", () => {
	for (const side of ["server", "client"] as const) {
		test(`a peer RESET_STREAM fails the native ${side}'s read with the peer's code and leaves its writable usable`, async () => {
			expect(await nativeAfterWasmPeerReset(side)).toStrictEqual({
				read: {
					error: {
						code: "E_STREAM_RESET",
						source: "stream",
						streamErrorCode: 42,
					},
				},
				write: { ok: "undefined" },
				writeAgain: { ok: "undefined" },
				peerRead: { ok: 3 },
			});
		}, 30_000);
	}
});

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		const register = c.knownDivergence
			? (name: string, fn: () => Promise<void>, ms: number) =>
					test.todo(`${name} [${c.knownDivergence}]`, fn, ms)
			: test;
		if (c.knownDivergence && c.wasmMatchesExpected) {
			test(`${c.name} [wasm alone]`, async () => {
				expect(await c.run("wasm")).toStrictEqual(c.expected);
			}, 30_000);
		}
		register(
			c.name,
			async () => {
				const native = await c.run("native");
				const wasm = await c.run("wasm");
				expect(wasm).toStrictEqual(native);
				if ("expected" in c) expect(native).toStrictEqual(c.expected);
			},
			30_000,
		);
	}
});
