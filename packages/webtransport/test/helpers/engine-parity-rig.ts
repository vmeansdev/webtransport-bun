/**
 * Rig and shared helpers for the engine parity suite (test/cross-engine/engine-parity-*.test.ts).
 */
import { afterAll } from "bun:test";
import {
	connect as connectNative,
	createServer as createNativeRootServer,
	type MetricsSnapshot,
	WebTransport,
} from "../../src/index.js";
import {
	createServer,
	type PortableCreateServerOptions,
	type PortableServer,
	type PortableServerSession,
} from "../../src/portable.js";
import {
	connectWasm,
	type WasmConnectOptions,
	WasmWebTransport,
} from "../../src/wasm/api.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import {
	InMemoryRelay,
	type UdpTransport,
} from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "./certs.js";
import { readWithTimeout, sleep, withTimeout } from "./harness.js";
import { nextRelayPort } from "./network.js";
import { loadWasmModule, wasmAvailable } from "./wasm-availability.js";

export type Engine = "native" | "wasm";

export type ClientTransport = WebTransport | WasmWebTransport;

export type Rig = {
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
	openRoot(options?: RootClientOptions): Promise<RootSession>;
	close(): Promise<void>;
};

export type RootClientOptions = {
	log?: (event: { level: string; msg: string }) => void;
	debug?: boolean;
	limits?: Record<string, number>;
	untrusted?: boolean;
	/** Connect through a path the function it is handed silences. */
	onCut?: (cut: () => void) => void;
};

export type ServerOptions = Partial<
	Omit<PortableCreateServerOptions, "backend" | "onSession" | "tls">
>;

export type ParityCase = {
	name: string;
	run(engine: Engine): Promise<unknown>;
	/** Optionally pin the shared answer too, not only equality. */
	expected?: unknown;
};

export const WAIT_MS = 5000;
export const IDLE_LIMITS = { idleTimeoutMs: 1000, handshakeTimeoutMs: 500 };

/** A loopback UDP forwarder for one client that drops everything once cut. */
export async function cutProxy(targetPort: number) {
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

export const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the native test certificate");
afterAll(() => cert.cleanup());
export const nativeTls = { certPem: cert.certPem, keyPem: cert.keyPem };

export const wasmModule = wasmAvailable ? await loadWasmModule() : null;

export async function startRig(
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
		// Parallel processes cannot reserve a shared UDP port in a JS-local set.
		const server = await createServer({
			host: "127.0.0.1",
			port: 0,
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
				return session as unknown as RootSession;
			},
			async close() {
				for (const c of clients) c.close();
				await withTimeout(server.close(), WAIT_MS, "native server close");
			},
		};
	}

	if (!wasmModule) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const serverAddr = { address: "127.0.0.1", port: nextRelayPort(7100, 1000) };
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
		const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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
			return client as unknown as RootSession;
		},
		async close() {
			for (const c of clients) c.close();
			await withTimeout(server.close(), WAIT_MS, "wasm server close");
		},
	};
}

export async function withRig<T>(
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

export type Outcome =
	| { ok: unknown }
	| { error: { code: string | null; message: string } };

export function describeError(error: unknown): {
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
export async function outcome(fn: () => unknown): Promise<Outcome> {
	try {
		const value = await fn();
		return { ok: value === undefined ? "undefined" : value };
	} catch (error) {
		return { error: describeError(error) };
	}
}

/** `"settled"` if `promise` settles within `ms`, else `"pending"`. */
export async function settledWithin(promise: Promise<unknown>, ms: number) {
	const settled = promise.then(
		() => "settled" as const,
		() => "settled" as const,
	);
	return Promise.race([settled, sleep(ms).then(() => "pending" as const)]);
}

export type StreamErrorShape = {
	code: string | null;
	source: unknown;
	streamErrorCode: unknown;
};

/**
 * How an operation on a stream ended, with the fields a caller branches on.
 * The message is free text and differs between engines, so it is left out.
 */
export async function streamOutcome(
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

export type Side = "server" | "client";

export function writeOutcome(writer: WritableStreamDefaultWriter<Uint8Array>) {
	return streamOutcome(() =>
		withTimeout(writer.write(Uint8Array.of(3)), WAIT_MS, "write"),
	);
}

/** Write until a write fails (bounded), then once more. */
export async function writeUntilRefused(
	writer: WritableStreamDefaultWriter<Uint8Array>,
) {
	for (let i = 0; i < 100; i++) {
		const first = await writeOutcome(writer);
		if ("error" in first) return { first, again: await writeOutcome(writer) };
		await sleep(20);
	}
	return { first: "never refused", again: null };
}

/**
 * A stream the server opened, seen by a client that accepted it: the server
 * already wrote one byte and the client read it.
 */
export async function serverCreatedPair(rig: Rig) {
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
export async function readBytes(
	reader: Parameters<typeof readWithTimeout<Uint8Array>>[0],
	count: number,
) {
	const bytes: number[] = [];
	const deadline = performance.now() + WAIT_MS;
	while (bytes.length < count) {
		const remaining = deadline - performance.now();
		if (remaining <= 0) throw new Error("read bytes exceeded deadline");
		const { done, value } = await readWithTimeout(
			reader,
			remaining,
			"read bytes",
		);
		if (done) break;
		bytes.push(...value);
	}
	return bytes;
}

export type ByobReader = {
	read(view: Uint8Array): Promise<{ done: boolean; value?: Uint8Array }>;
	cancel(reason?: unknown): Promise<void>;
};

export type BudgetSession = {
	sendDatagram(data: Uint8Array): Promise<void>;
	incomingDatagrams(): AsyncIterable<Uint8Array>;
	metricsSnapshot(): { queuedBytes: number };
	close(info?: { code?: number; reason?: string }): void;
};

export type BudgetRig = {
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
export async function startBudgetRig(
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
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits,
			onSession: (s) => accepted(s),
		});
		const client = new WebTransport(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
				limits: clientLimits,
			},
		);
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
	const serverAddr = { address: "127.0.0.1", port: nextRelayPort(9100, 1000) };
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
		const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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

export async function withBudgetRig<T>(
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

type RootSession = StreamOpener & {
	readonly closed: Promise<{ code?: number; reason?: string }>;
};

export type StreamOpener = {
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
export async function rootPair(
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
		const serverAddr = {
			address: "127.0.0.1",
			port: nextRelayPort(9100, 1000),
		};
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
		const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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

export type CreditSide = "client" | "server";

export const refusedWith = (code: string) => ({
	error: { code, source: "session", streamErrorCode: null },
});

export type LogLine = { level?: unknown; msg?: unknown };
export type Snapshotting = { metricsSnapshot(): { streamsIdle?: number } };
export type W3CBidi = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
};

/**
 * A root server and a client of `engine`, both logging into `logs`: the
 * client is the engine's own session (`connect()` / `connectWasm()`) for
 * metrics, wrapped in its W3C facade for streams. `serverMetrics` reads the
 * server's `metricsSnapshot()`.
 */
export async function idlePair(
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
	let serverMetrics: () => MetricsSnapshot;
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
		serverMetrics = () => server.metricsSnapshot();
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
		const serverAddr = {
			address: "127.0.0.1",
			port: nextRelayPort(9100, 1000),
		};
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
		serverMetrics = () => server.metricsSnapshot();
		const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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
		serverMetrics,
		serverLogs,
		clientLogs,
		close,
	};
}

/** Open a bidi stream on `client` and write one byte so the peer sees it. */
export async function openWritten(client: ClientTransport, byte: number) {
	const stream = (await withTimeout(
		client.createBidirectionalStream(),
		WAIT_MS,
		"open",
	)) as W3CBidi;
	const writer = stream.writable.getWriter();
	await withTimeout(writer.write(new Uint8Array([byte])), WAIT_MS, "write");
	return { stream, writer, reader: stream.readable.getReader() };
}

export async function acceptNext(
	incoming: Parameters<typeof readWithTimeout<W3CBidi>>[0],
): Promise<W3CBidi> {
	const { value } = await readWithTimeout(incoming, WAIT_MS, "accept");
	if (!value) throw new Error("incoming streams ended");
	return value;
}
