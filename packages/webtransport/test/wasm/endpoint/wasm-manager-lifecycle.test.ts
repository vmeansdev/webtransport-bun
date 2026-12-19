import { describe, expect, jest, test } from "bun:test";
import { MessageChannel } from "node:worker_threads";
import { WebTransportError } from "../../../src/shared/errors.js";
import {
	normalizeWasmEndpointOptions,
	type TicketStoreHost,
	WasmTransportManager,
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import {
	mapDatagramSendError,
	openAdditionalWasmSession,
} from "../../../src/wasm/manager/manager-ops.js";
import {
	InMemoryRelay,
	type UdpTransport,
} from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import { fakeModuleWithHostTokens } from "../../helpers/wasm-limits-setup.js";

function managerFor(
	wasm: WasmModule,
	udp: UdpTransport,
	store?: TicketStoreHost,
) {
	return WasmTransportManager.create(
		wasm,
		udp,
		false,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		null,
		normalizeWasmEndpointOptions({
			limits: { handshakeTimeoutMs: 100 },
			enable0Rtt: !!store,
		}),
		undefined,
		store,
	);
}

function closedEvent(sid: number, detail = "") {
	const bytes = new TextEncoder().encode(detail);
	return Uint8Array.of(9, 1, sid, 0, 0, bytes.length, ...bytes);
}

describe("WASM secondary CONNECT lifecycle", () => {
	for (const accepted of [true, false]) {
		test(`a host timeout retires the session before engine cancellation returns ${accepted}`, async () => {
			const events = [Uint8Array.of(2, 1, 0)];
			const wasm = fakeModuleWithHostTokens(new Set(), events);
			wasm.wt_open_session = () => 4;
			wasm.wt_send_datagram = () => true;
			const cancelled: unknown[][] = [];
			const pendingAtCancel: boolean[] = [];
			wasm.wt_close_session = (...args) => {
				pendingAtCancel.push(manager.sessionBook.sessions.has("1:4"));
				cancelled.push(args);
				events.push(
					Uint8Array.of(2, 1, 4),
					Uint8Array.of(5, 1, 4, 3, 1),
					closedEvent(4),
				);
				return accepted;
			};
			const manager = managerFor(wasm, new InMemoryRelay().a);
			try {
				const sibling = manager.connectClient("localhost");
				await withTimeout(sibling.ready, 500, "primary ready");
				const opening = manager.openSession(sibling.conn);
				const pending = manager.sessionBook.sessions.get("1:4");
				expect(pending).toBeDefined();
				await expect(
					withTimeout(opening, 1_000, "secondary deadline"),
				).rejects.toMatchObject({ code: "E_HANDSHAKE_TIMEOUT" });
				if (!pending) throw new Error("pending CONNECT was not registered");
				await expect(
					withTimeout(pending.closed, 500, "secondary closed"),
				).rejects.toMatchObject({
					code: "E_HANDSHAKE_TIMEOUT",
				});
				expect(cancelled).toEqual([[1, 1, 4n, 0, ""]]);
				expect(
					pendingAtCancel,
					"secondary retired before cancellation",
				).toEqual([false]);
				// Repeat late events in the opposite order, after the open returned.
				events.push(closedEvent(4), Uint8Array.of(2, 1, 4));
				manager.endpoint.pump();
				expect([...manager.sessionBook.sessions.values()]).toEqual([sibling]);
				expect(manager.streamRegistry.streams.size).toBe(0);
				await sibling.sendDatagram(Uint8Array.of(1));
			} finally {
				await manager.close();
			}
		});
	}

	test("the first pump routes a refusal or a successful open to its caller", async () => {
		const events = [Uint8Array.of(2, 1, 0)];
		const wasm = fakeModuleWithHostTokens(new Set(), events);
		const manager = managerFor(wasm, new InMemoryRelay().a);
		let cancels = 0;
		wasm.wt_close_session = () => {
			cancels++;
			return true;
		};
		try {
			const primary = manager.connectClient("localhost");
			wasm.wt_open_session = () => {
				events.push(closedEvent(4, "E_LIMIT_EXCEEDED: secondary refused"));
				return 4;
			};
			await expect(
				withTimeout(manager.openSession(primary.conn), 500, "early refusal"),
			).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });
			expect(manager.activeSessionCount).toBe(1);
			expect(cancels).toBe(0);
			wasm.wt_open_session = () => {
				events.push(Uint8Array.of(2, 1, 8));
				return 8;
			};
			const secondary = await withTimeout(
				manager.openSession(primary.conn),
				500,
				"early establish",
			);
			expect(secondary.sessionId).toBe(8n);
			expect(manager.activeSessionCount).toBe(2);
		} finally {
			await manager.close();
		}
	});
});

describe("WASM endpoint close completion", () => {
	test("close from a datagram callback rejects a parked FIN even if the receive callback throws", async () => {
		const events = [Uint8Array.of(2, 1, 0)];
		const tokens = new Set([1]);
		const wasm = fakeModuleWithHostTokens(tokens, events);
		const fins: number[] = [];
		wasm.wt_open_stream = () => 19;
		wasm.wt_stream_finish = (_, handle) => {
			fins.push(handle);
		};
		const released: number[] = [];
		wasm.wt_release_host_reservation = (_, token) => {
			released.push(token);
			return tokens.delete(token);
		};
		let freed = 0;
		wasm.wt_close_endpoint = () => {
			freed++;
		};
		const transport = new InMemoryRelay().a;
		let borrowedCloses = 0;
		transport.close = () => {
			borrowedCloses++;
		};
		const manager = managerFor(wasm, transport);
		const primary = manager.connectClient("localhost");
		await withTimeout(primary.ready, 500, "callback primary ready");
		const stream = primary.createBidirectionalStream();
		const finished = stream.finish();
		let finSettled = false;
		const markFin = () => {
			finSettled = true;
		};
		void finished.then(markFin, markFin);
		await Bun.sleep(0);
		expect(fins, "FIN submitted on live stream before teardown").toEqual([19]);
		expect(finSettled, "unacknowledged FIN pending before callback").toBe(
			false,
		);
		expect([...manager.streamRegistry.streams.keys()]).toEqual([19]);
		expect([...manager.sessionBook.liveClientConns]).toEqual([1]);
		const calls: Promise<void>[] = [];
		const sources: string[] = [];
		const failures: unknown[] = [];
		const failure = new Error("recv callback failed");
		manager.onCallbackError = (e) => failures.push(e);
		stream.onSessionEnded(() => {
			sources.push("stream end");
			calls.push(manager.close());
			throw failure;
		});
		manager.onClosed(() => {
			sources.push("closed");
			calls.push(manager.close());
		});
		primary.onDatagram(() => {
			sources.push("datagram");
			calls.push(manager.close());
		});
		events.push(Uint8Array.of(3, 1, 0, 1, 99, 1));
		manager.endpoint.pump();
		await expect(
			withTimeout(finished, 500, "callback FIN"),
		).rejects.toMatchObject({ code: "E_SESSION_CLOSED" });
		expect(sources).toEqual(["datagram", "stream end", "closed"]);
		expect(calls).toHaveLength(3);
		for (const close of calls) expect(close).toBe(manager.close());
		await manager.close();
		expect(failures).toEqual([failure]);
		expect(failures[0]).toBe(failure);
		expect(released).toEqual([1]);
		expect(freed).toBe(1);
		expect(borrowedCloses).toBe(0);
		expect(manager.streamRegistry.streams.size).toBe(0);
		expect(manager.sessionBook.liveClientConns.size).toBe(0);
		expect(tokens.size).toBe(0);
	});

	test("ticket persistence and owned release run concurrently and transport failure takes precedence", async () => {
		const steps: string[] = [];
		const failures: unknown[] = [];
		const wasm = fakeModuleWithHostTokens(new Set());
		wasm.wt_dump_client_ticket = () => {
			steps.push("dump");
			return Uint8Array.of(1);
		};
		wasm.wt_close_endpoint = () => {
			steps.push("free");
		};
		const releaseFailure = new Error("socket release refused");
		const ticketFailure = new Error("ticket store refused");
		let failPut!: (error: Error) => void;
		let reentrant: Promise<void> | undefined;
		const udp = new InMemoryRelay().a;
		const manager = managerFor(wasm, udp, {
			get: async () => null,
			take: async () => null,
			put: () => {
				steps.push("put");
				reentrant = manager.close();
				return new Promise<void>((_, reject) => {
					failPut = reject;
				});
			},
		});
		udp.close = async () => {
			steps.push("release");
			throw releaseFailure;
		};
		manager.ownTransport(udp);
		manager.rememberAuthority("localhost");
		manager.onCallbackError = (error) => {
			failures.push(error);
			throw new Error("reporting failed");
		};
		const closing = manager.close();
		expect(reentrant).toBe(closing);
		expect(steps).toEqual(["dump", "put", "free", "release"]);
		let settled = false;
		const markSettled = () => {
			settled = true;
		};
		void closing.then(markSettled, markSettled);
		await Bun.sleep(0);
		expect(settled).toBe(false);
		failPut(ticketFailure);
		const rejection = await closing.then(
			() => undefined,
			(error: unknown) => error,
		);
		expect(rejection).toMatchObject({ code: "E_INTERNAL" });
		expect((rejection as Error).message).toContain(releaseFailure.message);
		expect((rejection as Error).cause, "owned failure preserved as cause").toBe(
			releaseFailure,
		);
		expect(failures).toContain(ticketFailure);
		expect(failures).toContain(rejection);
		expect(failures).toHaveLength(2);
		expect(manager.close()).toBe(closing);
	});

	test("owned transport timeout boundary is exactly five seconds", async () => {
		// A message turn lets all Promise reactions run without advancing the fake clock.
		const flush = () =>
			new Promise<void>((resolve) => {
				const { port1, port2 } = new MessageChannel();
				port1.once("message", () => {
					port1.close();
					port2.close();
					resolve();
				});
				port2.postMessage(null);
			});
		jest.useFakeTimers();
		let finish!: () => void;
		try {
			const udp = new InMemoryRelay().a;
			let closeCalls = 0;
			udp.close = () => {
				closeCalls++;
				return new Promise<void>((resolve) => {
					finish = resolve;
				});
			};
			const manager = managerFor(fakeModuleWithHostTokens(new Set()), udp);
			manager.ownTransport(udp);
			const states: unknown[] = [];
			const reported: unknown[] = [];
			manager.onCallbackError = (error) => reported.push(error);
			const closing = manager.close();
			void closing.then(
				() => states.push("resolved"),
				(error) => states.push(error),
			);
			jest.advanceTimersByTime(4999);
			await flush();
			expect(states, "owned transport still pending at 4999ms").toEqual([]);
			jest.advanceTimersByTime(1);
			await flush();
			expect(states, "owned transport timed out at 5000ms").toEqual([
				expect.objectContaining({ code: "E_BACKPRESSURE_TIMEOUT" }),
			]);
			finish();
			await flush();
			expect(manager.close()).toBe(closing);
			expect(states).toHaveLength(1);
			expect(closeCalls, "owned UDP closed once").toBe(1);
			expect(reported, "single timeout report after late close").toHaveLength(
				1,
			);
			expect(reported[0], "same timeout reaches the hook").toBe(states[0]);
		} finally {
			finish?.();
			jest.useRealTimers();
		}
	});

	test("a stalled custom owned transport rejects at the close deadline", async () => {
		const udp = new InMemoryRelay().a;
		let rejectLate!: (error: Error) => void;
		udp.close = () =>
			new Promise<void>((_, reject) => {
				rejectLate = reject;
			});
		const manager = managerFor(fakeModuleWithHostTokens(new Set()), udp);
		manager.ownTransport(udp);
		const closing = manager.close();
		await expect(
			withTimeout(closing, 6_500, "bounded owned close"),
		).rejects.toMatchObject({
			code: "E_BACKPRESSURE_TIMEOUT",
			message: expect.stringContaining("5000ms"),
		});
		expect(manager.close()).toBe(closing);
		rejectLate(new Error("late socket rejection"));
	}, 7_000);
});

test("datagram fallback checks the exact live session and logs only throttling", async () => {
	const manager = managerFor(
		fakeModuleWithHostTokens(new Set(), [Uint8Array.of(2, 1, 0)]),
		new InMemoryRelay().a,
	);
	const logs: unknown[] = [];
	try {
		const primary = manager.connectClient("localhost");
		await withTimeout(primary.ready, 500, "primary ready");
		const host = {
			endpoint: manager.endpoint,
			sessionBook: manager.sessionBook,
			emitLog: (...args: unknown[]) => {
				logs.push(args);
			},
		};
		expect(mapDatagramSendError(host, 1, 0n, "").code).toBe("E_QUEUE_FULL");
		expect(mapDatagramSendError(host, 1, 4n, "").code).toBe("E_SESSION_CLOSED");
		expect(mapDatagramSendError(host, 2, 0n, "").code).toBe("E_SESSION_CLOSED");
		// A connection without QUIC datagrams: the engine's code wins over the
		// live session's queue-full fallback, as on native. Disabled locally is
		// an engine fault, since every transport it builds enables them.
		for (const [detail, code] of [
			["E_SESSION_CLOSED: peer does not support datagrams", "E_SESSION_CLOSED"],
			["E_INTERNAL: datagrams are disabled locally", "E_INTERNAL"],
		] as const) {
			expect(mapDatagramSendError(host, 1, 0n, detail)).toMatchObject({
				code,
				message: detail,
			});
		}
		expect(logs).toEqual([]);
		const detail = "E_LIMIT_EXCEEDED: send refused";
		expect(mapDatagramSendError(host, 1, 0n, detail).code).toBe(
			"E_LIMIT_EXCEEDED",
		);
		expect(logs).toEqual([
			["limit_exceeded", { context: "sendDatagram", detail }],
		]);
	} finally {
		await manager.close();
	}
});

test("secondary refusal reports its limit once and clears the deadline", async () => {
	jest.useFakeTimers();
	try {
		const baseline = jest.getTimerCount();
		const logs: unknown[] = [];
		const failure = new WebTransportError(
			"E_LIMIT_EXCEEDED",
			"E_LIMIT_EXCEEDED: refused",
		);
		type Params = Parameters<typeof openAdditionalWasmSession>[0];
		const params = {
			endpoint: { _allocateSession: () => 4n, pump: () => {} },
			options: normalizeWasmEndpointOptions({}),
			sessions: new Map(),
			ensureSession: () => ({ ready: Promise.reject(failure) }),
			logger: {
				emitLog: (...args: unknown[]) => {
					logs.push(args);
				},
			},
			conn: 1,
		} as unknown as Params;
		const attempt = openAdditionalWasmSession(params);
		expect(jest.getTimerCount(), "pending CONNECT arms deadline").toBe(
			baseline + 1,
		);
		await expect(attempt).rejects.toBe(failure);
		expect(logs).toEqual([
			["limit_exceeded", { context: "open_session", detail: failure.message }],
		]);
		expect(jest.getTimerCount()).toBe(baseline);
	} finally {
		jest.useRealTimers();
	}
});

test("endpoint errors use stderr when no callback reporter is installed", async () => {
	const manager = managerFor(
		fakeModuleWithHostTokens(new Set()),
		new InMemoryRelay().a,
	);
	const failure = new Error("event probe");
	const messages: unknown[][] = [];
	const original = console.error;
	try {
		console.error = (...args: unknown[]) => {
			messages.push(args);
		};
		manager.endpoint.onError?.(failure);
	} finally {
		console.error = original;
		await manager.close();
	}
	expect(messages).toEqual([
		["wasm transport: event callback threw:", failure],
	]);
});
