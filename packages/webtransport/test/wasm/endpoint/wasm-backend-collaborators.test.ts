import { describe, expect, test } from "bun:test";
import { withTimeout } from "../../helpers/harness.js";
import { childResult, runChild } from "../../helpers/child.js";
import { ManagerLogger } from "../../../src/wasm/manager/manager-logger.js";
import {
	closeManagerResources,
	hydrateManagerTickets,
	readManagerTlsSnapshot,
	updateManagerTls,
} from "../../../src/wasm/manager/manager-tls.js";
import type { WasmNormalizedEndpointOptions } from "../../../src/wasm/options-defaults.js";
import { sessionConnectionStats } from "../../../src/wasm/session/session-stats.js";
import type { WasmEndpoint } from "../../../src/wasm/endpoint/endpoint.js";
import type { ConnStatsSnapshot } from "../../../src/wasm/endpoint/endpoint-helpers.js";
import {
	clientConstructionError,
	isConstructorOptions,
	MemoryTicketStoreHost,
	parseDest,
} from "../../../src/wasm/endpoint/endpoint-types.js";

const ZERO_STATS = {
	bytesSent: 0,
	bytesReceived: 0,
	packetsSent: 0,
	packetsReceived: 0,
	datagrams: { droppedIncoming: 0 },
};

function snapshot(
	overrides: Partial<ConnStatsSnapshot> = {},
): ConnStatsSnapshot {
	return {
		bytesSent: 10,
		bytesReceived: 20,
		packetsSent: 3,
		packetsReceived: 4,
		datagrams: { droppedIncoming: 1 },
		smoothedRttMs: 12,
		...overrides,
	};
}

describe("sessionConnectionStats", () => {
	test("returns zeroed stats when no snapshot is available", () => {
		expect(sessionConnectionStats(null, 0)).toEqual(ZERO_STATS);
	});

	test("returns zeroed stats when the snapshot carries an error", () => {
		expect(sessionConnectionStats(snapshot({ error: "gone" }), 0)).toEqual(
			ZERO_STATS,
		);
	});

	test("still counts the drops above the endpoint without a snapshot", () => {
		expect(sessionConnectionStats(null, 2).datagrams).toEqual({
			droppedIncoming: 2,
		});
	});

	test("passes the counters through and adds the drops above the endpoint", () => {
		const out = sessionConnectionStats(snapshot(), 5);
		expect(out).toEqual({
			bytesSent: 10,
			bytesReceived: 20,
			packetsSent: 3,
			packetsReceived: 4,
			datagrams: { droppedIncoming: 6 },
		});
		expect("smoothedRttMs" in out).toBe(false);
	});
});

describe("ManagerLogger", () => {
	test("emit before set is a no-op", () => {
		expect(() => new ManagerLogger().emit("x", { a: 1 })).not.toThrow();
	});

	test("redacts PEM fields unless debug is on", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), false);
		logger.emit("tls", {
			certPem: "c",
			KEYPEM: "k",
			defaultCertHashBase64: "h",
			n: 1,
		});
		expect(events).toEqual([{ type: "tls", defaultCertHashBase64: "h", n: 1 }]);
	});

	test("delivers PEM fields in debug mode", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), true);
		logger.emit("tls", { certPem: "c", KEYPEM: "k" });
		expect(events).toEqual([{ type: "tls", certPem: "c", KEYPEM: "k" }]);
	});

	test("a throwing logger does not propagate", () => {
		const logger = new ManagerLogger();
		logger.set(() => {
			throw new Error("boom");
		}, false);
		expect(() => logger.emit("x", {})).not.toThrow();
	});

	test("set(null) stops delivery", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), false);
		logger.emit("a", {});
		logger.set(null, false);
		logger.emit("b", {});
		expect(events).toEqual([{ type: "a" }]);
	});
});

/** A stand-in endpoint carrying only the methods a helper reaches for. */
function fakeEndpoint(methods: Record<string, unknown>): WasmEndpoint {
	return methods as unknown as WasmEndpoint;
}

function logSink() {
	const logged: { type: string; fields?: Record<string, unknown> }[] = [];
	return {
		logged,
		emit: (type: string, fields?: Record<string, unknown>) => {
			logged.push({ type, fields });
		},
	};
}

describe("wasm manager TLS helpers", () => {
	test("a TLS update on a build without wt_update_tls is refused with E_UNSUPPORTED_ARGUMENT", async () => {
		const log = logSink();
		await expect(
			withTimeout(
				updateManagerTls(fakeEndpoint({}), {}, log.emit),
				1000,
				"unsupported TLS update",
			),
		).rejects.toMatchObject({ code: "E_UNSUPPORTED_ARGUMENT" });
		expect(log.logged).toEqual([]);
	});

	test("a refused TLS update throws the refusal's own code and logs it; one without a code is E_TLS", async () => {
		for (const [refusal, code] of [
			["E_LIMIT_EXCEEDED: too many SNI entries", "E_LIMIT_EXCEEDED"],
			["bad key", "E_TLS"],
		] as const) {
			const log = logSink();
			const endpoint = fakeEndpoint({
				updateTls: () => JSON.stringify({ error: refusal }),
			});
			const [result] = await withTimeout(
				Promise.allSettled([updateManagerTls(endpoint, {}, log.emit)]),
				1000,
				"TLS update refusal",
			);
			expect(result.status, "refusal rejects").toBe("rejected");
			expect(result).toMatchObject({
				status: "rejected",
				reason: { code, message: refusal },
			});
			expect(log.logged).toEqual([
				{ type: "tls_update_failed", fields: { error: refusal } },
			]);
		}
	});

	test("a TLS snapshot falls back to the reject-unknown default when the build has none or it is not JSON", () => {
		const fallback = {
			unknownSniPolicy: "reject" as const,
			defaultCertPresent: true,
			sniServerNames: [],
		};
		expect(readManagerTlsSnapshot(fakeEndpoint({}))).toEqual(fallback);
		expect(
			readManagerTlsSnapshot(fakeEndpoint({ tlsSnapshot: () => "{" })),
		).toEqual(fallback);
		expect(
			readManagerTlsSnapshot(
				fakeEndpoint({
					tlsSnapshot: () =>
						JSON.stringify({
							unknownSniPolicy: "default",
							defaultCertPresent: false,
							sniServerNames: ["a.test"],
						}),
				}),
			),
		).toEqual({
			unknownSniPolicy: "default",
			defaultCertPresent: false,
			sniServerNames: ["a.test"],
		});
	});

	test("a ticket store whose take rejects leaves the connect without a ticket and reports the error", async () => {
		const log = logSink();
		const reported: unknown[] = [];
		const failure = new Error("store down");
		const imported = await hydrateManagerTickets({
			endpoint: fakeEndpoint({
				importClientTicket: () => {
					throw new Error("must not import");
				},
			}),
			ticketStore: {
				get: async () => null,
				put: async () => {},
				take: async () => {
					throw failure;
				},
			},
			options: {
				enable0Rtt: true,
				limits: { handshakeTimeoutMs: 1000 },
			} as WasmNormalizedEndpointOptions,
			authority: "localhost:443",
			emitLog: log.emit,
			reportResourceError: (e) => reported.push(e),
		});
		expect(imported).toBe(false);
		expect(log.logged).toEqual([
			{ type: "ticket_hydrate_failed", fields: { authority: "localhost:443" } },
		]);
		expect(reported).toHaveLength(1);
		expect(reported[0], "same retrieval failure").toBe(failure);
	});

	test("endpoint teardown runs every step even when a step and the error reporter both throw", async () => {
		const steps: string[] = [];
		const boom = () => {
			throw new Error("boom");
		};
		await closeManagerResources({
			endpoint: fakeEndpoint({
				holdReleases: () => steps.push("holdReleases"),
				beginClose: () => {
					steps.push("beginClose");
					boom();
				},
				finishClose: () => steps.push("finishClose"),
			}),
			sessions: new Map([["s", { _markClosed: () => steps.push("session") }]]),
			streams: new Map([
				[1, { _closeFromConnection: () => steps.push("stream") }],
			]),
			streamSessionIds: new Map([[1, "s"]]),
			liveClientConns: new Set([1]),
			hostReservations: new Set([
				{
					release: () => {
						steps.push("reservation");
						return boom();
					},
				},
			]),
			rejectDatagramWaiters: () => steps.push("datagrams"),
			closeListeners: new Set([() => steps.push("listener")]),
			takeOwnedTransport: () => ({
				send() {},
				onPacket() {},
				close() {
					steps.push("transport");
				},
			}),
			captureSnapshot: () => steps.push("snapshot"),
			reportError: () => {
				steps.push("reported");
				boom();
			},
		});
		// Releases are held before the sessions are marked, so none frees
		// budget the engine would fill from the transport before the close.
		expect(steps).toEqual([
			"holdReleases",
			"session",
			"beginClose",
			"reported",
			"datagrams",
			"stream",
			"reservation",
			"reported",
			"snapshot",
			"finishClose",
			"transport",
			"listener",
		]);
	});
});

describe("wasm endpoint types", () => {
	test("a memory ticket store's get copies without consuming; take consumes once", async () => {
		const store = new MemoryTicketStoreHost();
		const ticket = Uint8Array.of(1, 2, 3);
		await store.put("k", ticket);
		ticket[0] = 9;
		const got = await store.get("k");
		expect(got).toEqual(Uint8Array.of(1, 2, 3));
		(got as Uint8Array)[1] = 9;
		expect(await store.get("k")).toEqual(Uint8Array.of(1, 2, 3));
		expect(await store.take("k")).toEqual(Uint8Array.of(1, 2, 3));
		expect(await store.take("k")).toBeNull();
		expect(await store.get("k")).toBeNull();
	});

	test("parseDest splits on the last colon and unbrackets an IPv6 host", () => {
		expect(parseDest("127.0.0.1:443")).toEqual({
			address: "127.0.0.1",
			port: 443,
		});
		expect(parseDest("[::1]:4433")).toEqual({ address: "::1", port: 4433 });
	});

	test("a client construction failure keeps a coded message and prefixes E_INTERNAL otherwise", () => {
		const tls = clientConstructionError("E_TLS: no usable CA certificate");
		expect([tls.code, tls.message]).toEqual([
			"E_TLS",
			"E_TLS: no usable CA certificate",
		]);
		const other = clientConstructionError(undefined);
		expect([other.code, other.message]).toEqual([
			"E_INTERNAL",
			"E_INTERNAL: unknown error",
		]);
	});

	test("constructor options are told apart from session event callbacks", () => {
		expect(isConstructorOptions({ limits: {}, rateLimits: {} } as never)).toBe(
			true,
		);
		expect(isConstructorOptions({ onConnected: () => {} })).toBe(false);
	});
});

test("one retry pass preserves FIFO and the remaining session-byte charge", async () => {
	const { DatagramWaiters } = await import(
		"../../../src/wasm/manager/manager-datagram-waiters.js"
	);
	const { normalizeWasmEndpointOptions } = await import(
		"../../../src/wasm/api.js"
	);
	const queue = new DatagramWaiters({
		options: normalizeWasmEndpointOptions({
			limits: {
				maxQueuedBytesPerSession: 3,
				maxQueuedBytesPerStream: 3,
				backpressureTimeoutMs: 1000,
			},
		}),
		recordBackpressureWait: () => {},
		recordBackpressureTimeout: () => {},
	});
	let capacity = 1;
	const attempts: number[][] = [];
	const sender = {
		_trySendDatagram: (bytes: Uint8Array) => {
			attempts.push(Array.from(bytes));
			if (capacity < bytes.length) return false;
			capacity -= bytes.length;
			return true;
		},
	};
	const first = queue.await(sender, Uint8Array.of(1));
	const second = queue.await(sender, Uint8Array.of(2, 3));
	const results = Promise.allSettled([first, second]);
	try {
		queue.wake();
		queue.wake();
		await Promise.resolve();
		expect(attempts, "complete queued bytes").toEqual([[1], [2, 3]]);
		expect(queue.has(sender)).toBe(true);
		const excess = queue.await(sender, Uint8Array.of(4, 5));
		await expect(excess).rejects.toMatchObject({ code: "E_QUEUE_FULL" });
		capacity = 2;
		queue.wake();
		expect(await withTimeout(results, 2000, "retry settlement")).toEqual([
			{ status: "fulfilled", value: undefined },
			{ status: "fulfilled", value: undefined },
		]);
		expect(attempts).toEqual([[1], [2, 3], [2, 3]]);
		expect(queue.has(sender)).toBe(false);
		capacity = 3;
		const refill = queue.await(sender, Uint8Array.of(7, 8, 9));
		queue.wake();
		const [refilled] = await withTimeout(
			Promise.allSettled([refill]),
			2000,
			"refill after drain",
		);
		expect(refilled, "full capacity after drain").toEqual({
			status: "fulfilled",
			value: undefined,
		});
		expect(attempts).toEqual([[1], [2, 3], [2, 3], [7, 8, 9]]);
		expect(queue.has(sender)).toBe(false);
	} finally {
		queue.reject();
	}
});

test("relay falls back to a timer macrotask when setImmediate is absent", async () => {
	const relay = new URL(
		"../../../src/wasm/transport/wasm-relay.ts",
		import.meta.url,
	);
	const child = await runChild(
		`
		Reflect.deleteProperty(globalThis, "setImmediate");
		const { InMemoryRelay } = await import(${JSON.stringify(relay.href)});
		const { a, b } = new InMemoryRelay();
		const received = [];
		b.onPacket((bytes) => received.push(bytes[0]));
		const packet = new Uint8Array([37]);
		a.send(packet, {address: "127.0.0.1", port: 5544});
		packet[0] = 90;
		await Promise.resolve();
		const early = received.length;
		setTimeout(() => report({early, received}), 10);
	`,
		{},
		3000,
	);
	expect(childResult(child)).toEqual({ early: 0, received: [37] });
});
