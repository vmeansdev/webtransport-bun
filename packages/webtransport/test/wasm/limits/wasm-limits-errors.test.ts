import { describe, expect, test } from "bun:test";
import {
	WasmSession,
	WasmStream,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	E_STOP_SENDING,
	E_STREAM_RESET,
	WebTransportError,
} from "../../../src/shared/errors.js";
import { readWithTimeout } from "../../helpers/harness.js";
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

describe("wasm resource governor (Task 6 RED)", () => {
	test("WASM draining settles for local close, remote close, and connect failure", async () => {
		const local = controlledFacadeSession();
		const localFacade = new WasmWebTransport(local.session);
		localFacade.close();
		await expect(
			settlesPromptly(localFacade.draining),
		).resolves.toBeUndefined();

		const remote = controlledFacadeSession();
		const remoteFacade = new WasmWebTransport(remote.session);
		remote.resolveClosed({ code: 7, reason: "remote close" });
		await expect(
			settlesPromptly(remoteFacade.draining),
		).resolves.toBeUndefined();

		const failed = controlledFacadeSession();
		const failedFacade = new WasmWebTransport(failed.session);
		failedFacade.closed.catch(() => {});
		failed.rejectClosed(new Error("connect failed"));
		await expect(
			settlesPromptly(failedFacade.draining),
		).resolves.toBeUndefined();

		// The peer's WT_DRAIN_SESSION settles `draining` on its own, with the
		// session still open.
		const drained = controlledFacadeSession();
		const drainedFacade = new WasmWebTransport(drained.session);
		drained.resolveDraining();
		await expect(
			settlesPromptly(drainedFacade.draining),
		).resolves.toBeUndefined();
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
		const manager = operationManager(
			fakeOperationModule({
				sendDatagram: false,
				lastError: "E_QUEUE_FULL: datagram send queue blocked",
			}),
		);
		const facade = new WasmWebTransport(manager.connectClient("localhost"));

		facade.close();
		await expect(
			facade.datagrams.writable.getWriter().write(new Uint8Array([1])),
		).rejects.toMatchObject({ code: E_SESSION_CLOSED });
		await expect(facade.createBidirectionalStream()).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
		});
		await expect(facade.createUnidirectionalStream()).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
		});

		manager.close();
	});

	test("WASM manager preserves stable openStream and connectClient error codes", async () => {
		const exhaustedManager = operationManager(
			fakeOperationModule({
				openStream: -1,
				lastError: "E_LIMIT_EXCEEDED: stream capacity unavailable",
			}),
		);
		expect(() =>
			exhaustedManager.connectClient("localhost").createBidirectionalStream(),
		).toThrow(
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
		expect(() =>
			closedManager.connectClient("localhost").createUnidirectionalStream(),
		).toThrow(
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
		expect(() =>
			operationManager(connectExhausted).connectClient("localhost"),
		).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: "E_LIMIT_EXCEEDED",
			}),
		);

		const connectClosed = fakeOperationModule({
			connect: -1,
			lastError: "E_SESSION_CLOSED: endpoint is closed",
		});
		expect(() =>
			operationManager(connectClosed).connectClient("localhost"),
		).toThrow(
			expect.objectContaining({
				name: WebTransportError.name,
				code: E_SESSION_CLOSED,
			}),
		);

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

		const readyFailure = transport.ready.catch((error) => error);
		const closedFailure = transport.closed.catch((error) => error);
		session._markClosed(
			{ code: 0, reason: "timed out" },
			"E_HANDSHAKE_TIMEOUT: WebTransport CONNECT timed out",
		);

		const [readyError, closedError] = await Promise.all([
			readyFailure,
			closedFailure,
		]);
		expect(readyError).toBeInstanceOf(WebTransportError);
		expect(closedError).toBeInstanceOf(WebTransportError);
		expect((readyError as WebTransportError).code).toBe("E_HANDSHAKE_TIMEOUT");
		expect((closedError as WebTransportError).code).toBe("E_HANDSHAKE_TIMEOUT");
		expect(closedError).toBe(readyError);
	});

	test("transport-level pre-establishment close still rejects ready and closed with one typed fallback error", async () => {
		const { manager } = fakeManager();
		const session = new WasmSession(manager, 1, 1n, 1200);
		const transport = new WasmWebTransport(session);

		const readyFailure = transport.ready.catch((error) => error);
		const closedFailure = transport.closed.catch((error) => error);
		session._markClosed({ code: 0, reason: undefined });

		const [readyError, closedError] = await Promise.all([
			readyFailure,
			closedFailure,
		]);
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
				expect(pair.clientSession.maxDatagramSize).toBeGreaterThan(0);
				expect(pair.clientSession.maxDatagramSize).toBeLessThan(64 * 1024);
				expect(facade.datagrams.maxDatagramSize).toBe(
					pair.clientSession.maxDatagramSize,
				);
				await expect(
					pair.clientSession.sendDatagram(new Uint8Array(64 * 1024)),
				).rejects.toMatchObject({ code: E_QUEUE_FULL });
			} finally {
				pair.clientManager.close();
				pair.serverManager.close();
			}
		},
	);

	test("WASM stream writes expose stable stop, reset, close, and timeout errors", async () => {
		const stoppedManager = operationManager(fakeOperationModule({}));
		const stopped = stoppedManager
			.connectClient("localhost")
			.createUnidirectionalStream();
		stopped._pushStopped(41);
		await expect(stopped.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_STOP_SENDING,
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
		});
		resetManager.close();

		const closedManager = operationManager(fakeOperationModule({}));
		const closed = closedManager
			.connectClient("localhost")
			.createUnidirectionalStream();
		closedManager.close();
		await expect(closed.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: E_SESSION_CLOSED,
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
				streamErrorCode: 91,
			}),
		);
	});
});
