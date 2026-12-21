/**
 * Engine parity: session lifecycle (idle timeouts, session caps, handshake
 * rate and timeout, server counters, client log events) on both engines,
 * asserting equal normalised results (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import {
	connect as connectNative,
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import {
	InMemoryRelay,
	type UdpTransport,
} from "../../src/wasm/transport/wasm-relay.js";
import {
	type ClientTransport,
	type Engine,
	IDLE_LIMITS,
	nativeTls,
	type Outcome,
	outcome,
	type ParityCase,
	rootPair,
	settledWithin,
	WAIT_MS,
	wasmModule,
	withBudgetRig,
	withRig,
} from "../helpers/engine-parity-rig.js";
import { readWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { nextRelayPort } from "../helpers/network.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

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
		const server = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits,
			rateLimits,
			onSession: () => {},
		});
		open = async () => {
			const wt = new WebTransport(`https://127.0.0.1:${server.address.port}`, {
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
		const serverAddr = {
			address: "127.0.0.1",
			port: nextRelayPort(9100, 1000),
		};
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
			const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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
	let discardedReply = false;
	let dial: () => Promise<unknown>;
	let close: () => Promise<void>;
	if (engine === "native") {
		const native = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			limits,
			onSession: () => {},
		});
		server = native;
		let forwarded = false;
		const back = await Bun.udpSocket({
			socket: {
				data() {
					discardedReply = true;
				},
			},
		});
		const front = await Bun.udpSocket({
			hostname: "127.0.0.1",
			port: 0,
			socket: {
				data(_socket, data) {
					if (forwarded) return;
					forwarded = true;
					back.send(data, native.address.port, "127.0.0.1");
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
		const serverAddr = {
			address: "127.0.0.1",
			port: nextRelayPort(9100, 1000),
		};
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
		const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
		const inner = relay.endpoint(addr);
		let forwarded = false;
		const firstOnly: UdpTransport = {
			send(data, dest) {
				if (forwarded) return;
				forwarded = true;
				inner.send(data, dest);
			},
			// Match the native return path. A server close at the same
			// deadline must not race the client's independent timeout.
			onPacket: () =>
				inner.onPacket(() => {
					discardedReply = true;
				}),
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
		expect(
			await dialed,
			"stalled client must hit its own handshake deadline",
		).toMatchObject({ error: { code: "E_HANDSHAKE_TIMEOUT" } });
		expect(discardedReply, "stalled relay discarded a server response").toBe(
			true,
		);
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
	const deadline = performance.now() + 2000;
	while (true) {
		const remaining = deadline - performance.now();
		if (remaining <= 0) break;
		const next = await outcome(() =>
			withTimeout(open(), remaining, "slot readmission deadline"),
		);
		if ("ok" in next) {
			expect(
				performance.now(),
				"admission must finish within two seconds",
			).toBeLessThanOrEqual(deadline);
			return { readmittedWithin2s: true };
		}
		expect(next.error.code, "only capacity refusals are retryable").toBe(
			"E_LIMIT_EXCEEDED",
		);
		await sleep(100);
	}
	return { readmittedWithin2s: false };
}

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
	"a refusal at the server's maxSessions",
	"an untrusted certificate",
];

const warn = (msg: string) => ({ level: "warn", msg });
type LogObservation = {
	connect: string | null;
	events: { level: string; msg: string }[];
	shutdown?: { code?: number; reason?: string };
};
const LOG_EXPECTED: Record<LogScenario, LogObservation> = {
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
		shutdown: { code: 3993, reason: "E_SERVER_CLOSING" },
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
			const serverAddr = {
				address: "127.0.0.1",
				port: nextRelayPort(9100, 1000),
			};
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
				const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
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
		const failures: unknown[] = [];
		for (const fn of cleanup) {
			try {
				await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
			} catch (error) {
				failures.push(error);
			}
		}
		if (failures.length)
			throw new AggregateError(failures, "refusal fixture cleanup failed");
	}
}

/**
 * The `{ level, msg }` sequence a root client's `log` gets in `scenario`,
 * with `debug` off, and how its connect ended when that is the point.
 */
async function clientLogSequence(
	engine: Engine,
	scenario: LogScenario,
	shutdownAfterRefusal = false,
): Promise<LogObservation> {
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
		let shutdown: LogObservation["shutdown"];
		const held: unknown[] = [];
		switch (scenario) {
			case "a local close": {
				const session = await rig.openRoot({ log });
				await session.createBidirectionalStream();
				session.close();
				await withTimeout(
					session.closed,
					WAIT_MS,
					"local close before log snapshot",
				);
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
					await expect(
						withTimeout(
							Promise.resolve().then(() =>
								session.createUnidirectionalStream(),
							),
							WAIT_MS,
							"stream cap",
						),
					).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });
				}
				// A live client can observe the rig's shutdown as a second log
				// event. Settle the intended close before returning the event list.
				if (shutdownAfterRefusal) {
					await rig.session();
					await withTimeout(
						rig.server.close(),
						WAIT_MS,
						"server close after refusal",
					);
					shutdown = await withTimeout(
						session.closed,
						WAIT_MS,
						"peer shutdown after refusal",
					);
				} else {
					session.close();
					await withTimeout(
						session.closed,
						WAIT_MS,
						"local close after refusal",
					);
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
				expect(
					await withTimeout(session.closed, WAIT_MS, "idle close"),
					"idle log requires actual timeout closure",
				).toMatchObject({ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" });
				break;
			}
			case "a server shutdown": {
				const session = await rig.openRoot({ log });
				await rig.session();
				await withTimeout(rig.server.close(), WAIT_MS, "server close");
				shutdown = await withTimeout(
					session.closed,
					WAIT_MS,
					"client observes server shutdown",
				);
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
			...(scenario === "a server shutdown" || shutdownAfterRefusal
				? { shutdown }
				: {}),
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

const cases: ParityCase[] = [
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
	...LOG_SCENARIOS.map(
		(scenario): ParityCase => ({
			name: `a root client's log gets the same events after ${scenario}`,
			expected: LOG_EXPECTED[scenario],
			run: (engine) => clientLogSequence(engine, scenario),
		}),
	),
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	test("root client logs follow the server shutdown code on each engine", async () => {
		expect(
			await clientLogSequence("native", "a server shutdown"),
		).toStrictEqual(LOG_EXPECTED["a server shutdown"]);
		expect(await clientLogSequence("wasm", "a server shutdown")).toStrictEqual({
			connect: null,
			shutdown: { code: 0, reason: "endpoint closed" },
			events: [],
		});
	}, 30_000);
	test("an open client observes server shutdown after the stream-cap refusal", async () => {
		const refusal = "a local stream-cap refusal";
		const warning = LOG_EXPECTED[refusal].events;
		const closing = LOG_EXPECTED["a server shutdown"];
		expect(await clientLogSequence("native", refusal, true)).toStrictEqual({
			...closing,
			events: [...warning, ...closing.events],
		});
		expect(await clientLogSequence("wasm", refusal, true)).toStrictEqual({
			connect: null,
			shutdown: { code: 0, reason: "endpoint closed" },
			events: warning,
		});
	}, 30_000);
	for (const c of cases) {
		test(c.name, async () => {
			const native = await c.run("native");
			const wasm = await c.run("wasm");
			expect(wasm).toStrictEqual(native);
			expect(
				c,
				"every lifecycle case requires an independent oracle",
			).toHaveProperty("expected");
			expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});
