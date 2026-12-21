import { describe, expect, spyOn, test } from "bun:test";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	E_STOP_SENDING,
	E_STREAM_RESET,
	WebTransportError,
} from "../../../src/shared/errors.js";
import {
	WasmSession,
	WasmStream,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";
import {
	controlledFacadeSession,
	fakeManager,
	fakeOperationModule,
	operationManager,
	realManagedPair,
	requireValue,
	settlesPromptly,
} from "../../helpers/wasm-limits-setup.js";

async function checkPending(signal: Promise<unknown>, label: string) {
	let settled = false;
	const mark = () => {
		settled = true;
	};
	void signal.then(mark, mark);
	await Bun.sleep(0);
	expect(settled, label).toBe(false);
}

async function connectionFailure(transport: WasmWebTransport) {
	const [ready, closed] = await withTimeout(
		Promise.allSettled([transport.ready, transport.closed]),
		500,
		"pre-establishment failure",
	);
	expect(ready.status, "ready rejects on failed establishment").toBe(
		"rejected",
	);
	expect(closed.status, "closed rejects on failed establishment").toBe(
		"rejected",
	);
	if (ready.status !== "rejected" || closed.status !== "rejected")
		throw new Error("expected two rejections");
	return [ready.reason, closed.reason] as const;
}

describe("wasm resource governor (Task 6 RED)", () => {
	test("WASM draining settles for local close, remote close, and connect failure", async () => {
		const local = controlledFacadeSession();
		const localFacade = new WasmWebTransport(local.session);
		await checkPending(
			localFacade.draining,
			"local drain pending before close",
		);
		localFacade.close();
		await expect(
			settlesPromptly(localFacade.draining),
		).resolves.toBeUndefined();

		const remote = controlledFacadeSession();
		const remoteFacade = new WasmWebTransport(remote.session);
		await checkPending(
			remoteFacade.draining,
			"remote drain pending before close",
		);
		remote.resolveClosed({ code: 7, reason: "remote close" });
		await expect(
			settlesPromptly(remoteFacade.draining),
		).resolves.toBeUndefined();

		const failed = new WasmSession(fakeManager().manager, 1, 0n, 1200);
		const failedFacade = new WasmWebTransport(failed);
		await checkPending(failedFacade.ready, "connection not yet established");
		await checkPending(failedFacade.draining, "drain pending before failure");
		const rejected = connectionFailure(failedFacade);
		failed._markClosed({ code: 0 }, "E_HANDSHAKE_TIMEOUT: connect failed");
		await expect(
			settlesPromptly(failedFacade.draining),
		).resolves.toBeUndefined();
		await rejected;

		// The peer's WT_DRAIN_SESSION settles `draining` on its own, with the
		// session still open.
		const drained = controlledFacadeSession();
		const drainedFacade = new WasmWebTransport(drained.session);
		await checkPending(
			drainedFacade.draining,
			"wire drain pending before signal",
		);
		drained.resolveDraining();
		await expect(
			settlesPromptly(drainedFacade.draining),
		).resolves.toBeUndefined();
		await checkPending(drainedFacade.closed, "drain leaves session open");
		drainedFacade.close();
		await settlesPromptly(drainedFacade.closed);
	});

	test("WASM datagram promises and writable reject false sends with stable codes", async () => {
		const queueManager = operationManager(
			fakeOperationModule({
				sendDatagram: false,
				lastError: "E_QUEUE_FULL: datagram send queue blocked",
			}),
		);
		const queueSession = queueManager.connectClient("localhost");
		await expect(
			queueSession.sendDatagram(new Uint8Array([1])),
		).rejects.toMatchObject({
			code: E_QUEUE_FULL,
		});
		queueManager.close();

		const writableQueueManager = operationManager(
			fakeOperationModule({
				sendDatagram: false,
				lastError: "E_QUEUE_FULL: datagram send queue blocked",
			}),
		);
		const writableFacade = new WasmWebTransport(
			writableQueueManager.connectClient("localhost"),
		);
		await expect(
			writableFacade.datagrams.writable.getWriter().write(new Uint8Array([1])),
		).rejects.toMatchObject({ code: E_QUEUE_FULL });
		writableQueueManager.close();

		const closedManager = operationManager(fakeOperationModule({}));
		const closedSession = closedManager.connectClient("localhost");
		const facade = new WasmWebTransport(closedSession);
		closedManager.close();
		await expect(facade.closed).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
		});
		await expect(
			facade.datagrams.writable.getWriter().write(new Uint8Array([1])),
		).rejects.toMatchObject({ code: E_SESSION_CLOSED });
		await expect(facade.createBidirectionalStream()).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
		});
		await expect(facade.createUnidirectionalStream()).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
		});
	});

	test("WASM datagram writable rejects immediate writes after local close as session closed", async () => {
		const module = fakeOperationModule({
			lastError: "E_QUEUE_FULL: datagram send queue blocked",
		});
		const sent: string[] = [];
		module.wt_send_datagram = () => {
			sent.push("send");
			return false;
		};
		module.wt_open_stream = (_, __, ___, bidi) => {
			sent.push(bidi ? "bidi" : "uni");
			return 17;
		};
		const manager = operationManager(module);
		const facade = new WasmWebTransport(manager.connectClient("localhost"));
		try {
			facade.close();
			// Start every operation before yielding to a close notification.
			const outcomes = await withTimeout(
				Promise.allSettled([
					facade.datagrams.writable.getWriter().write(new Uint8Array([1])),
					facade.createBidirectionalStream(),
					facade.createUnidirectionalStream(),
				]),
				500,
				"same-turn operations after local close",
			);
			const closed = {
				status: "rejected",
				reason: expect.objectContaining({
					code: "E_SESSION_CLOSED",
					source: "session",
					streamErrorCode: null,
				}),
			};
			expect(outcomes[0], "same-turn datagram rejected").toMatchObject(closed);
			expect(outcomes[1], "same-turn bidi rejected").toMatchObject(closed);
			expect(outcomes[2], "same-turn uni rejected").toMatchObject(closed);
			expect(sent, "closed session never dispatches operations").toEqual([]);
		} finally {
			await manager.close();
		}
	});

	test("WASM sequential opens after a rejected write and local close stay closed", async () => {
		// Fake module covers wrapper ordering, without a network handshake.
		for (const repeat of [false, true])
			for (const closeFirst of [true, false]) {
				const module = fakeOperationModule({
					lastError: "E_QUEUE_FULL: datagram send queue blocked",
				});
				const sent: string[] = [];
				module.wt_send_datagram = () => {
					sent.push("send");
					return false;
				};
				module.wt_open_stream = (_, __, ___, bidi) => {
					sent.push(bidi ? "bidi" : "uni");
					return 17;
				};
				const manager = operationManager(module);
				const close = spyOn(manager, "closeSession");
				const facade = new WasmWebTransport(manager.connectClient("localhost"));
				try {
					if (closeFirst) facade.close();
					const write = facade.datagrams.writable
						.getWriter()
						.write(new Uint8Array([1]));
					await expect(
						withTimeout(write, 500, "sequential write"),
						closeFirst
							? "local close wins over queue pressure"
							: "open session reports queue pressure",
					).rejects.toMatchObject({
						code: closeFirst ? E_SESSION_CLOSED : E_QUEUE_FULL,
					});
					if (!closeFirst) facade.close();
					expect(close, "first close dispatches once").toHaveBeenCalledTimes(1);
					if (repeat) {
						expect(
							() => facade.close(),
							"repeated public close stays harmless",
						).not.toThrow();
						expect(close, "no duplicate close dispatch").toHaveBeenCalledTimes(
							1,
						);
					}
					// Yield through each rejection before attempting the next operation.
					await expect(
						withTimeout(
							facade.createBidirectionalStream(),
							500,
							"sequential bidi",
						),
						closeFirst
							? "bidi after closed write"
							: "bidi after queue refusal and close",
					).rejects.toMatchObject({ code: E_SESSION_CLOSED });
					await expect(
						withTimeout(
							facade.createUnidirectionalStream(),
							500,
							"sequential uni",
						),
						closeFirst
							? "uni after closed write"
							: "uni after queue refusal and close",
					).rejects.toMatchObject({ code: E_SESSION_CLOSED });
					expect(sent, "only the pre-close write reaches the backend").toEqual(
						closeFirst ? [] : ["send"],
					);
				} finally {
					close.mockRestore();
					await manager.close();
				}
			}
	});

	test("WASM manager preserves stable openStream and connectClient error codes", async () => {
		const exhaustedManager = operationManager(
			fakeOperationModule({
				openStream: -1,
				lastError: "E_LIMIT_EXCEEDED: stream capacity unavailable",
			}),
		);
		const exhaustedSession = exhaustedManager.connectClient("localhost");
		expect(() => exhaustedSession.createBidirectionalStream()).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: "E_LIMIT_EXCEEDED",
			}),
		);
		exhaustedManager.close();

		const closedManager = operationManager(
			fakeOperationModule({
				openStream: -1,
				lastError: "E_SESSION_CLOSED: session not established",
			}),
		);
		const closedOpenSession = closedManager.connectClient("localhost");
		expect(() => closedOpenSession.createUnidirectionalStream()).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: E_SESSION_CLOSED,
			}),
		);
		closedManager.close();

		const connectExhausted = fakeOperationModule({
			connect: -1,
			lastError: "E_LIMIT_EXCEEDED: maxSessions reached",
		});
		const connectExhaustedManager = operationManager(connectExhausted);
		expect(() => connectExhaustedManager.connectClient("localhost")).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: "E_LIMIT_EXCEEDED",
			}),
		);
		await connectExhaustedManager.close();

		const connectClosed = fakeOperationModule({
			connect: -1,
			lastError: "E_SESSION_CLOSED: endpoint is closed",
		});
		const connectClosedManager = operationManager(connectClosed);
		expect(() => connectClosedManager.connectClient("localhost")).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: E_SESSION_CLOSED,
			}),
		);
		await connectClosedManager.close();

		const sentinelClosedManager = operationManager(
			fakeOperationModule({ connect: 0 }),
		);
		expect(() => sentinelClosedManager.connectClient("localhost")).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: E_SESSION_CLOSED,
			}),
		);
		expect(
			(
				sentinelClosedManager as unknown as {
					sessionBook: { sessions: Map<number, WasmSession> };
				}
			).sessionBook.sessions.size,
		).toBe(0);
		sentinelClosedManager.close();
	});

	test("pre-establishment failure rejects ready and closed with the same typed error", async () => {
		const { manager } = fakeManager();
		const session = new WasmSession(manager, 1, 1n, 1200);
		const transport = new WasmWebTransport(session);

		const rejected = connectionFailure(transport);
		session._markClosed(
			{ code: 0, reason: "timed out" },
			"E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out",
		);

		const [readyError, closedError] = await rejected;
		expect(readyError).toBeInstanceOf(WebTransportError);
		expect(closedError).toBeInstanceOf(WebTransportError);
		expect((readyError as WebTransportError).code).toBe("E_HANDSHAKE_TIMEOUT");
		expect((closedError as WebTransportError).code).toBe("E_HANDSHAKE_TIMEOUT");
		expect(readyError.message).toContain("WebTransport CONNECT timed out");
		expect(closedError).toBe(readyError);
	});

	test("transport-level pre-establishment close still rejects ready and closed with one typed fallback error", async () => {
		const { manager } = fakeManager();
		const session = new WasmSession(manager, 1, 1n, 1200);
		const transport = new WasmWebTransport(session);

		const rejected = connectionFailure(transport);
		session._markClosed({ code: 0, reason: undefined });

		const [readyError, closedError] = await rejected;
		expect(readyError).toBeInstanceOf(WebTransportError);
		expect(closedError).toBeInstanceOf(WebTransportError);
		expect((readyError as WebTransportError).code).toBe(E_SESSION_CLOSED);
		expect((closedError as WebTransportError).code).toBe(E_SESSION_CLOSED);
		expect((readyError as WebTransportError).message).toContain(
			"closed before session established",
		);
		expect(closedError).toBe(readyError);
	});

	test.skipIf(!wasmAvailable)(
		"effective maxDatagramSize clamps to transport capacity and oversize sends stay stable",
		async () => {
			const pair = await realManagedPair({ maxDatagramSize: 100_000 });
			try {
				const facade = new WasmWebTransport(pair.clientSession);
				const pathMax = pair.clientManager.endpoint.maxDatagramSize(
					pair.clientSession.conn,
					pair.clientSession.sessionId,
				);
				expect(
					pair.clientSession.maxDatagramSize,
					"real session reports negotiated maximum",
				).toBe(pathMax);
				expect(pair.clientSession.maxDatagramSize).toBeGreaterThan(0);
				expect(pair.clientSession.maxDatagramSize).toBeLessThan(64 * 1024);
				expect(facade.datagrams.maxDatagramSize).toBe(
					pair.clientSession.maxDatagramSize,
				);
				await expect(
					pair.clientSession.sendDatagram(new Uint8Array(64 * 1024)),
				).rejects.toMatchObject({ code: E_QUEUE_FULL });
			} finally {
				await Promise.all([
					pair.clientManager.close(),
					pair.serverManager.close(),
				]);
			}
		},
	);

	test("raw datagram boundaries follow the smaller configured or path limit", async () => {
		const module = fakeOperationModule({});
		let pathLimit = 431;
		const sent: number[] = [];
		module.wt_max_datagram_size = () => pathLimit;
		module.wt_send_datagram = (_, __, ___, data) => {
			sent.push(data.length);
			return true;
		};
		const manager = operationManager(module);
		try {
			const session = manager.connectClient("localhost");
			session._markEstablished();
			const facade = new WasmWebTransport(session);
			expect(facade.datagrams.maxDatagramSize, "lower path cap applied").toBe(
				431,
			);
			await session.sendDatagram(new Uint8Array(431));
			await expect(
				session.sendDatagram(new Uint8Array(432)),
				"path cap rejects first excess byte",
			).rejects.toMatchObject({
				code: "E_QUEUE_FULL",
				message: "E_QUEUE_FULL",
			});
			pathLimit = 1400;
			expect(
				facade.datagrams.maxDatagramSize,
				"configured cap after path growth",
			).toBe(1200);
			await session.sendDatagram(new Uint8Array(1200));
			await expect(
				session.sendDatagram(new Uint8Array(1201)),
			).rejects.toMatchObject({
				code: "E_QUEUE_FULL",
				message: "E_QUEUE_FULL",
			});
			expect(sent, "only exact-limit payloads dispatched").toEqual([431, 1200]);
		} finally {
			await manager.close();
		}
	});

	test("WASM stream writes expose stable stop, reset, close, and timeout errors", async () => {
		const stoppedManager = operationManager(fakeOperationModule({}));
		const stopped = stoppedManager
			.connectClient("localhost")
			.createUnidirectionalStream();
		stopped._pushStopped(41);
		await expect(stopped.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_STOP_SENDING,
			source: "stream",
			streamErrorCode: 41,
		});
		stoppedManager.close();

		const resetManager = operationManager(
			fakeOperationModule({
				streamWrite: -1,
				lastError: "E_STREAM_RESET: stream write failed",
			}),
		);
		const reset = resetManager
			.connectClient("localhost")
			.createUnidirectionalStream();
		await expect(reset.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_STREAM_RESET,
			source: "stream",
		});
		resetManager.close();

		const closedManager = operationManager(fakeOperationModule({}));
		const closed = closedManager
			.connectClient("localhost")
			.createUnidirectionalStream();
		closedManager.close();
		await expect(closed.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
			source: "session",
			streamErrorCode: null,
		});

		const { manager: stalledManager } = fakeManager({
			backpressureTimeoutMs: 100,
		});
		const stalled = new WasmStream(stalledManager, 1, 31, false, false);
		await expect(stalled.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_BACKPRESSURE_TIMEOUT,
		});
	});

	test("WASM readable reset rejects with a stable stream error and peer code", async () => {
		const { manager } = fakeManager();
		const session = new WasmSession(manager, 1, 1n, 1200);
		const facade = new WasmWebTransport(session);
		const incoming = new WasmStream(manager, 1, 24, false, true);
		const outerReader = facade.incomingUnidirectionalStreams.getReader();
		const outerRead = readWithTimeout(
			outerReader,
			100,
			"wasm limits outer unidirectional read",
		);
		session._pushIncomingStream(incoming);
		const readable = requireValue((await outerRead).value, "incoming stream");
		outerReader.releaseLock();
		const readableReader = readable.getReader();
		const pendingRead = readWithTimeout(
			readableReader,
			100,
			"wasm limits pending readable reset",
		);

		incoming._pushReset(91);
		await expect(pendingRead).rejects.toEqual(
			expect.objectContaining({
				name: WebTransportError.name,
				code: E_STREAM_RESET,
				source: "stream",
				streamErrorCode: 91,
			}),
		);
	});
});
