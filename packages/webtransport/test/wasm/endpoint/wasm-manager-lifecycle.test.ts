import { describe, expect, jest, test } from "bun:test";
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
			wasm.wt_close_session = (...args) => {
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
				await expect(pending!.closed).rejects.toMatchObject({
					code: "E_HANDSHAKE_TIMEOUT",
				});
				expect(cancelled).toEqual([[1, 1, 4n, 0, ""]]);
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
		const stream = primary.createBidirectionalStream();
		const finished = stream.finish();
		const calls: Promise<void>[] = [];
		const failures: unknown[] = [];
		const failure = new Error("recv callback failed");
		manager.onCallbackError = (e) => failures.push(e);
		stream.onSessionEnded(() => {
			calls.push(manager.close());
			throw failure;
		});
		manager.onClosed(() => {
			calls.push(manager.close());
		});
		primary.onDatagram(() => {
			calls.push(manager.close());
		});
		events.push(Uint8Array.of(3, 1, 0, 1, 99, 1));
		manager.endpoint.pump();
		await expect(
			withTimeout(finished, 500, "callback FIN"),
		).rejects.toMatchObject({ code: "E_SESSION_CLOSED" });
		expect(calls).toHaveLength(3);
		for (const close of calls) expect(close).toBe(manager.close());
		await manager.close();
		expect(failures).toEqual([failure]);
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
		expect(failures).toContain(ticketFailure);
		expect(failures).toContain(rejection);
		expect(failures).toHaveLength(2);
		expect(manager.close()).toBe(closing);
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
		await expect(openAdditionalWasmSession(params)).rejects.toBe(failure);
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
