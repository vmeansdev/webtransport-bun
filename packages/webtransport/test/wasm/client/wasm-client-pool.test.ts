import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
	__resetWasmClientPoolForTests,
	connectWasm,
	connectWasmUnified,
	createWasmServer,
	MemoryTicketStoreHost,
	serveOverUdp,
	type WasmConnectOptions,
	type WasmEndpointOptions,
	type WasmSession,
	type WasmTransportManager,
	WasmWebTransport,
	wasmClientPoolMetricsSnapshot,
} from "../../../src/wasm/api.js";
import type { TicketStoreHost } from "../../../src/wasm/endpoint/endpoint.js";
import { __setWasmClientPoolLimitForTests } from "../../../src/wasm/client/wasm-endpoint-pool.js";
import {
	InMemoryRelay,
	type UdpTransport,
} from "../../../src/wasm/transport/wasm-relay.js";
import { readWithTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const LOCAL = "127.0.0.1";

type SpyUdp = UdpTransport & { readonly closes: number };

function spyUdp(relay: InMemoryRelay, port: number): SpyUdp {
	const inner = relay.endpoint({ address: LOCAL, port });
	const state = { closes: 0 };
	return {
		send: (data, dest) => inner.send(data, dest),
		onPacket: (cb) => inner.onPacket(cb),
		close() {
			state.closes += 1;
		},
		get closes() {
			return state.closes;
		},
	};
}

async function until(
	predicate: () => boolean,
	ms: number,
	label: string,
): Promise<void> {
	const deadline = Date.now() + ms;
	while (!predicate()) {
		if (Date.now() > deadline) throw new Error(`${label} not met in ${ms}ms`);
		await Bun.sleep(10);
	}
}

async function bounded<T>(
	promise: Promise<T>,
	ms: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<T>((_, reject) => {
				timer = setTimeout(
					() => reject(new Error(`${label} timed out after ${ms}ms`)),
					ms,
				);
			}),
		]);
	} finally {
		if (timer) clearTimeout(timer);
	}
}

const servers: WasmTransportManager[] = [];

type TestServer = {
	manager: WasmTransportManager;
	sessions: WasmSession[];
};

function startServer(
	relay: InMemoryRelay,
	port: number,
	opts: WasmEndpointOptions = {},
): TestServer {
	const sessions: WasmSession[] = [];
	const manager = createWasmServer(
		wasm,
		relay.endpoint({ address: LOCAL, port }),
		(session) => {
			sessions.push(session);
			session.onDatagram((d) => {
				void session.sendDatagram(d);
			});
		},
		`${LOCAL}:${port}`,
		`${LOCAL}:0`,
		opts,
	);
	servers.push(manager);
	return { manager, sessions };
}

function connectPooled(
	relay: InMemoryRelay,
	clientPort: number,
	serverPort: number,
	opts: WasmConnectOptions = {},
	udp: UdpTransport = relay.endpoint({ address: LOCAL, port: clientPort }),
) {
	return connectWasm(
		wasm,
		udp,
		"pool.example:4433",
		`${LOCAL}:5000`,
		`${LOCAL}:${serverPort}`,
		{ allowPooling: true, ...opts },
	);
}

async function closeSession(session: WasmSession): Promise<void> {
	session.close();
	await bounded(
		session.closed.catch(() => {}),
		3000,
		"session.closed",
	);
}

beforeEach(() => {
	__resetWasmClientPoolForTests();
});

afterEach(() => {
	__setWasmClientPoolLimitForTests(undefined);
	__resetWasmClientPoolForTests();
	for (const s of servers.splice(0)) void s.close().catch(() => {});
});

describe("wasm client pool key", () => {
	test.skipIf(!wasmAvailable)(
		"a pooled connect reaches the server it asked for, not the first caller's",
		async () => {
			const relay = new InMemoryRelay();
			const s1 = startServer(relay, 6101);
			const s2 = startServer(relay, 6102);
			const first = await connectPooled(relay, 7101, 6101);
			await first.session.ready;
			const second = await connectPooled(relay, 7102, 6102);
			await second.session.ready;
			expect(second.manager).not.toBe(first.manager);
			await until(
				() => s1.sessions.length === 1 && s2.sessions.length === 1,
				3000,
				"one session per server",
			);
		},
	);

	test.skipIf(!wasmAvailable)(
		"connects with different limits do not share a manager and each sees its own",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6111);
			const a = await connectPooled(relay, 7111, 6111, {
				limits: { maxDatagramSize: 300 },
			});
			const b = await connectPooled(relay, 7112, 6111, {
				limits: { maxDatagramSize: 400 },
			});
			await a.session.ready;
			await b.session.ready;
			expect(b.manager).not.toBe(a.manager);
			expect(a.session.maxDatagramSize).toBe(300);
			expect(b.session.maxDatagramSize).toBe(400);
		},
	);

	test.skipIf(!wasmAvailable)(
		"session and QPACK limits independently split the pool",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6112);
			const variants: WasmConnectOptions[] = [
				{},
				{ wtMaxSessions: 8 },
				{ qpackMaxTableCapacity: 2048 },
				{ qpackMaxTableCapacity: 2048, qpackBlockedStreams: 4 },
			];
			const managers = new Set<WasmTransportManager>();
			let port = 7120;
			for (const opts of variants) {
				const c = await connectPooled(relay, port++, 6112, opts);
				await c.session.ready;
				managers.add(c.manager);
			}
			expect(managers.size).toBe(variants.length);
		},
	);

	test.skipIf(!wasmAvailable)(
		"equivalent settings share one manager",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6113);
			const a = await connectPooled(relay, 7131, 6113);
			const b = await connectPooled(relay, 7132, 6113, {
				limits: { maxDatagramSize: 1200 },
				enableDynamicQpack: false,
			});
			await a.session.ready;
			await b.session.ready;
			expect(b.manager).toBe(a.manager);
			expect(wasmClientPoolMetricsSnapshot().hits).toBe(1);
		},
	);

	test.skipIf(!wasmAvailable)(
		"enable0Rtt together with allowPooling rejects with E_UNSUPPORTED_ARGUMENT",
		async () => {
			const relay = new InMemoryRelay();
			await expect(
				connectPooled(relay, 7141, 6114, { enable0Rtt: true }),
			).rejects.toMatchObject({ code: "E_UNSUPPORTED_ARGUMENT" });
		},
	);
});

describe("wasm client pool lifetime and ownership", () => {
	test.skipIf(!wasmAvailable)(
		"after manager.close() a new pooled connect gets a fresh manager",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6121);
			const first = await connectPooled(relay, 7201, 6121);
			await first.session.ready;
			await first.manager.close();
			expect(wasmClientPoolMetricsSnapshot().size).toBe(0);
			const second = await connectPooled(relay, 7202, 6121);
			await second.session.ready;
			expect(second.manager).not.toBe(first.manager);
			expect(second.manager.isClosed).toBe(false);
		},
	);

	test.skipIf(!wasmAvailable)(
		"eviction skips a manager with a live session and a full busy pool is E_LIMIT_EXCEEDED",
		async () => {
			__setWasmClientPoolLimitForTests(2);
			const relay = new InMemoryRelay();
			startServer(relay, 6122);
			const udpA = spyUdp(relay, 7211);
			const udpB = spyUdp(relay, 7212);
			const a = await connectPooled(
				relay,
				7211,
				6122,
				{ limits: { maxDatagramSize: 301 } },
				udpA,
			);
			await a.session.ready;
			const b = await connectPooled(
				relay,
				7212,
				6122,
				{ limits: { maxDatagramSize: 302 } },
				udpB,
			);
			await b.session.ready;
			await closeSession(b.session);

			// A is the least recently used but live, B is idle: B goes.
			const c = await connectPooled(relay, 7213, 6122, {
				limits: { maxDatagramSize: 303 },
			});
			await c.session.ready;
			expect(wasmClientPoolMetricsSnapshot().evictions).toBe(1);
			expect(b.manager.isClosed).toBe(true);
			expect(udpB.closes).toBe(1);
			expect(a.manager.isClosed).toBe(false);
			expect(udpA.closes).toBe(0);

			const echoed = new Promise<void>((resolve) =>
				a.session.onDatagram(() => resolve()),
			);
			await a.session.sendDatagram(new Uint8Array([1, 2, 3]));
			await bounded(echoed, 3000, "datagram echo on the surviving manager");

			await expect(
				connectPooled(relay, 7214, 6122, {
					limits: { maxDatagramSize: 304 },
				}),
			).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });
		},
	);

	test.skipIf(!wasmAvailable)(
		"on a pool hit the caller's unused transport is closed by the library",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6123);
			const udp1 = spyUdp(relay, 7221);
			const udp2 = spyUdp(relay, 7222);
			const first = await connectPooled(relay, 7221, 6123, {}, udp1);
			const second = await connectPooled(relay, 7222, 6123, {}, udp2);
			await second.session.ready;
			expect(second.manager).toBe(first.manager);
			expect(udp2.closes).toBe(1);
			expect(udp1.closes).toBe(0);
		},
	);

	test.skipIf(!wasmAvailable)(
		"a pool hit awaits asynchronous disposal and releases its lease if disposal fails",
		async () => {
			const relay = new InMemoryRelay();
			const server = startServer(relay, 6143);
			__setWasmClientPoolLimitForTests(1);
			const first = await connectPooled(relay, 7241, 6143);
			let release!: () => void;
			const udp = spyUdp(relay, 7242);
			udp.close = () =>
				new Promise<void>((resolve) => {
					release = resolve;
				});
			const opening = connectPooled(relay, 7242, 6143, {}, udp);
			await until(() => !!release, 500, "unused socket closing");
			expect(server.sessions).toHaveLength(1);
			release();
			const second = await bounded(opening, 1_000, "pooled dial");
			expect(second.manager).toBe(first.manager);
			await closeSession(first.session);
			await closeSession(second.session);

			udp.close = async () => {
				throw new Error("could not release unused port");
			};
			await expect(
				connectPooled(relay, 7242, 6143, {}, udp),
			).rejects.toMatchObject({ code: "E_INTERNAL" });
			expect(server.sessions).toHaveLength(2);
			const next = await connectPooled(relay, 7243, 6143, { wtMaxSessions: 2 });
			expect(first.manager.isClosed).toBe(true);
			expect(next.manager).not.toBe(first.manager);
		},
	);

	test.skipIf(!wasmAvailable)(
		"the pooled manager owns the transport it was created with",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6124);
			const udp1 = spyUdp(relay, 7231);
			const first = await connectPooled(relay, 7231, 6124, {}, udp1);
			await first.session.ready;
			expect(udp1.closes).toBe(0);
			await first.manager.close();
			expect(udp1.closes).toBe(1);
		},
	);
});

describe("wasm connection release", () => {
	test.skipIf(!wasmAvailable)(
		"after session.close() the server's connection ends and a non-pooled manager releases its socket",
		async () => {
			const relay = new InMemoryRelay();
			const limits = { handshakeTimeoutMs: 300 };
			const server = startServer(relay, 6131, { limits });
			const udp = spyUdp(relay, 7301);
			const { session, manager } = await connectWasm(
				wasm,
				udp,
				"localhost",
				`${LOCAL}:5000`,
				`${LOCAL}:6131`,
				{ limits },
			);
			await session.ready;
			await until(() => server.sessions.length === 1, 3000, "server session");
			const serverSession = server.sessions[0] as WasmSession;
			expect(serverSession.peer.port).not.toBe(0);
			session.close();
			await until(
				() => serverSession.peer.port === 0,
				3000,
				"server connection gone",
			);
			await until(() => udp.closes >= 1, 3000, "client socket released");
			expect(udp.closes).toBe(1);
			expect(manager.isClosed).toBe(true);
			expect(server.manager.metricsSnapshot().sessionsActive).toBe(0);
		},
	);

	test.skipIf(!wasmAvailable)(
		"a pooled manager keeps its socket and serves the next connect",
		async () => {
			const relay = new InMemoryRelay();
			const limits = { handshakeTimeoutMs: 300 };
			const server = startServer(relay, 6132, { limits });
			const udp = spyUdp(relay, 7311);
			const first = await connectPooled(relay, 7311, 6132, { limits }, udp);
			await first.session.ready;
			const serverSession = await bounded(
				(async () => {
					await until(() => server.sessions.length === 1, 3000, "session");
					return server.sessions[0] as WasmSession;
				})(),
				3500,
				"server session",
			);
			first.session.close();
			await until(
				() => serverSession.peer.port === 0,
				3000,
				"server connection gone",
			);
			expect(udp.closes).toBe(0);
			expect(first.manager.isClosed).toBe(false);
			const second = await connectPooled(relay, 7312, 6132, { limits });
			await second.session.ready;
			expect(second.manager).toBe(first.manager);
		},
	);
});

describe("wasm unified connect validates before dialing", () => {
	test.skipIf(!wasmAvailable)(
		"an invalid facade option leaves no session or connection on the server",
		async () => {
			const relay = new InMemoryRelay();
			const server = startServer(relay, 6141);
			await expect(
				connectWasmUnified(
					wasm,
					relay.endpoint({ address: LOCAL, port: 7401 }),
					"localhost",
					`${LOCAL}:5000`,
					`${LOCAL}:6141`,
					{ datagramsReadableType: "bogus" as never },
				),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			await Bun.sleep(400);
			expect(server.sessions.length).toBe(0);
			expect(server.manager.metricsSnapshot().sessionsActive).toBe(0);
		},
	);
});

describe("wasm facade datagram bound follows the session budget", () => {
	test.skipIf(!wasmAvailable)(
		"a 64 KiB per-session budget bounds the facade queue to that budget",
		async () => {
			const relay = new InMemoryRelay();
			const server = startServer(relay, 6151);
			const limits = {
				maxQueuedBytesPerSession: 64 * 1024,
				maxQueuedBytesPerStream: 64 * 1024,
			};
			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint({ address: LOCAL, port: 7501 }),
				"localhost",
				`${LOCAL}:5000`,
				`${LOCAL}:6151`,
				{ limits },
			);
			await session.ready;
			const facade = new WasmWebTransport(session);
			await facade.ready;
			await until(() => server.sessions.length === 1, 3000, "server session");
			const serverSession = server.sessions[0] as WasmSession;
			expect(session.maxQueuedBytesPerSession).toBe(64 * 1024);
			for (let i = 0; i < 100; i++) {
				await serverSession.sendDatagram(new Uint8Array(1000).fill(i));
			}
			// A full queue is not an arrival barrier. Reading before the last
			// packet arrives frees space for it and measures cumulative traffic.
			// This dedicated client has one session and no unrelated drops.
			await until(
				() =>
					session.metricsSnapshot().datagramsIn +
						manager.metricsSnapshot().datagramsDropped ===
					100,
				3000,
				"all 100 datagrams accepted or dropped before the first read",
			);
			expect(session.metricsSnapshot()).toMatchObject({
				datagramsIn: 65,
				queuedBytes: 65_000,
			});
			expect(manager.metricsSnapshot().datagramsDropped).toBe(35);
			const reader = facade.datagrams.readable.getReader();
			const seen = new Set<number>();
			let bytes = 0;
			for (let i = 0; i < 65; i++) {
				const next = await readWithTimeout(
					reader,
					1000,
					"facade datagram drain",
				);
				if (next.done) throw new Error("facade datagrams ended during drain");
				const id = next.value[0] as number;
				expect(id).toBeLessThan(100);
				expect(seen.has(id)).toBe(false);
				expect(next.value).toEqual(new Uint8Array(1000).fill(id));
				seen.add(id);
				bytes += next.value.byteLength;
			}
			expect(bytes).toBe(65_000);
			expect(session.metricsSnapshot().queuedBytes).toBe(0);
			reader.releaseLock();
		},
	);
});

class ScriptedTicketStore implements TicketStoreHost {
	takes = 0;
	puts = 0;
	constructor(
		private readonly script: {
			take?: "reject" | "hang";
			put?: "reject" | "hang";
		},
	) {}
	async get(): Promise<Uint8Array | null> {
		return null;
	}
	async take(): Promise<Uint8Array | null> {
		this.takes += 1;
		if (this.script.take === "reject") throw new Error("take exploded");
		if (this.script.take === "hang") return new Promise(() => {});
		return null;
	}
	async put(): Promise<void> {
		this.puts += 1;
		if (this.script.put === "reject") throw new Error("put exploded");
		if (this.script.put === "hang") return new Promise(() => {});
	}
}

describe("wasm ticket store failures", () => {
	test.skipIf(!wasmAvailable)(
		"a take() that rejects degrades to a full handshake with a reported error",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6161);
			const store = new ScriptedTicketStore({ take: "reject" });
			const { session, manager } = await bounded(
				connectWasm(
					wasm,
					relay.endpoint({ address: LOCAL, port: 7601 }),
					"localhost",
					`${LOCAL}:5000`,
					`${LOCAL}:6161`,
					{
						enable0Rtt: true,
						ticketStore: store,
						limits: { handshakeTimeoutMs: 400 },
					},
				),
				4000,
				"connect",
			);
			await session.ready;
			expect(session.has0Rtt).toBe(false);
			expect(manager.takeResourceError()).toContain("take exploded");
		},
	);

	test.skipIf(!wasmAvailable)(
		"a take() that never settles is abandoned after a bound derived from handshakeTimeoutMs",
		async () => {
			const relay = new InMemoryRelay();
			startServer(relay, 6162);
			const store = new ScriptedTicketStore({ take: "hang" });
			const { session, manager } = await bounded(
				connectWasm(
					wasm,
					relay.endpoint({ address: LOCAL, port: 7611 }),
					"localhost",
					`${LOCAL}:5000`,
					`${LOCAL}:6162`,
					{
						enable0Rtt: true,
						ticketStore: store,
						limits: { handshakeTimeoutMs: 400 },
					},
				),
				4000,
				"connect",
			);
			await session.ready;
			expect(session.has0Rtt).toBe(false);
			expect(manager.takeResourceError()).toContain(
				"ticketStore.take did not settle within 400ms",
			);
		},
	);

	test.skipIf(!wasmAvailable)(
		"a put() that never settles cannot hang manager.close()",
		async () => {
			const relay = new InMemoryRelay();
			const { manager: server, certHashBase64 } = await serveOverUdp(
				wasm,
				(localAddress, localPort) =>
					Promise.resolve(
						relay.endpoint({ address: localAddress, port: localPort }),
					),
				{
					localAddress: LOCAL,
					localPort: 6163,
					enable0Rtt: true,
					onSession: () => {},
				},
			);
			servers.push(server);
			const store = new ScriptedTicketStore({ put: "hang" });
			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint({ address: LOCAL, port: 7621 }),
				"localhost",
				`${LOCAL}:7621`,
				`${LOCAL}:6163`,
				{
					enable0Rtt: true,
					certHashBase64,
					ticketStore: store,
					limits: { handshakeTimeoutMs: 400 },
				},
			);
			await session.ready;
			for (let i = 0; i < 100; i++) {
				server.endpoint.pump();
				manager.endpoint.pump();
				await Bun.sleep(5);
			}
			const outcome = await bounded(
				manager.close().then(
					() => "resolved",
					() => "rejected",
				),
				4000,
				"manager.close()",
			);
			expect(store.puts).toBe(1);
			expect(outcome).toBe("rejected");
			expect(manager.takeResourceError()).toContain(
				"ticketStore.put did not settle within 400ms",
			);
		},
	);
});

describe("wasm server ticketStore", () => {
	test.skipIf(!wasmAvailable)(
		"createWasmServer rejects ticketStore with E_UNSUPPORTED_ARGUMENT",
		() => {
			const relay = new InMemoryRelay();
			expect(() =>
				createWasmServer(
					wasm,
					relay.endpoint({ address: LOCAL, port: 6171 }),
					() => {},
					`${LOCAL}:6171`,
					`${LOCAL}:0`,
					{ ticketStore: new ScriptedTicketStore({}) },
				),
			).toThrow(expect.objectContaining({ code: "E_UNSUPPORTED_ARGUMENT" }));
		},
	);

	test.skipIf(!wasmAvailable)(
		"serveOverUdp rejects ticketStore before binding",
		async () => {
			let binds = 0;
			await expect(
				serveOverUdp(
					wasm,
					async () => {
						binds += 1;
						throw new Error("must not bind");
					},
					{
						localPort: 6172,
						onSession: () => {},
						ticketStore: new ScriptedTicketStore({}),
					},
				),
			).rejects.toMatchObject({ code: "E_UNSUPPORTED_ARGUMENT" });
			expect(binds).toBe(0);
		},
	);
});
