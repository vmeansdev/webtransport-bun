import { describe, expect, test } from "bun:test";
import { StreamActivity } from "../../../src/shared/stream-idle.js";
import {
	normalizeWasmEndpointOptions,
	WasmSession,
	WasmStream,
	WasmTransportManager,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { readWithTimeout } from "../../helpers/harness.js";
import {
	fakeManager,
	fakeModuleWithHostTokens,
	requireValue,
	type TestReservation,
	testReservation,
} from "../../helpers/wasm-limits-setup.js";

describe("wasm resource governor", () => {
	test("pre-subscribe datagram bytes retain one reservation through exact limit and release on delivery", () => {
		const { manager, errors } = fakeManager({
			maxQueuedBytesGlobal: 4,
			maxQueuedBytesPerSession: 4,
			maxQueuedBytesPerStream: 4,
		});
		const session = new WasmSession(manager, 1, 1n, 4);
		const exact = testReservation(4);
		const excess = testReservation(1);

		session._pushDatagram(new Uint8Array(4), exact);
		expect(exact.released).toBe(false);
		session._pushDatagram(new Uint8Array(1), excess);
		expect(excess.released).toBe(true);
		expect(errors[0]).toMatchObject({
			message: "E_QUEUE_FULL: maxQueuedBytesPerSession reached",
		});

		let delivered = 0;
		session.onDatagram((data) => {
			delivered += data.length;
		});
		expect(delivered).toBe(4);
		expect(exact.released).toBe(true);
	});

	test("pre-subscribe bidi and uni stream queues use configured exact limits", () => {
		const { manager } = fakeManager({
			maxStreamsPerSessionBidi: 1,
			maxStreamsPerSessionUni: 1,
			maxStreamsGlobal: 2,
		});
		const session = new WasmSession(manager, 1, 1n, 1200);
		const calls: string[] = [];
		const stream = (bidi: boolean, id: number) =>
			({
				bidi,
				handle: id,
				_activity: new StreamActivity(),
				stop: (code: number) => calls.push(`stop:${id}:${code}`),
				reset: (code: number) => calls.push(`reset:${id}:${code}`),
				resume: () => calls.push(`resume:${id}`),
			}) as unknown as WasmStream;

		session._pushIncomingStream(stream(true, 1));
		session._pushIncomingStream(stream(false, 2));
		session._pushIncomingStream(stream(true, 3));
		session._pushIncomingStream(stream(false, 4));
		expect(calls).toEqual(["stop:3:0", "reset:3:0", "stop:4:0"]);

		const accepted: number[] = [];
		session.onIncomingStream((value) => accepted.push(value.handle));
		expect(accepted).toEqual([1, 2]);
		// Handing a stream out resumes it: it opened paused.
		expect(calls.slice(3)).toEqual(["resume:1", "resume:2"]);
	});

	test("per-stream buffered bytes keep reservations and reject limit+1", () => {
		const { manager, errors } = fakeManager({
			maxQueuedBytesGlobal: 4,
			maxQueuedBytesPerSession: 4,
			maxQueuedBytesPerStream: 4,
		});
		const stream = new WasmStream(manager, 1, 9, false, true);
		const exact = testReservation(4);
		const excess = testReservation(1);

		stream._pushData(new Uint8Array(4), false, exact);
		expect(exact.released).toBe(false);
		stream._pushData(new Uint8Array(1), false, excess);
		expect(excess.released).toBe(true);
		expect(errors[0]).toMatchObject({
			message: "E_QUEUE_FULL: maxQueuedBytesPerStream reached",
		});

		let delivered = 0;
		stream.onData((data) => {
			delivered += data.length;
		});
		expect(delivered).toBe(4);
		expect(exact.released).toBe(true);
	});

	test("per-stream overflow surfaces a reset to a late consumer instead of hanging it", () => {
		const { manager, errors } = fakeManager({
			maxQueuedBytesGlobal: 4,
			maxQueuedBytesPerSession: 4,
			maxQueuedBytesPerStream: 4,
		});
		const stream = new WasmStream(manager, 1, 9, false, true);
		stream._pushData(new Uint8Array(4), false, testReservation(4));
		stream._pushData(new Uint8Array(1), false, testReservation(1));
		expect(errors[0]).toMatchObject({
			message: "E_QUEUE_FULL: maxQueuedBytesPerStream reached",
		});

		// Buffered bytes are still delivered first, then the parked reset fires
		// for the late subscriber (previously it hung until peer reset/idle).
		const order: string[] = [];
		stream.onData((data) => order.push(`data:${data.length}`));
		stream.onReset((code) => order.push(`reset:${code}`));
		expect(order).toEqual(["data:4", "reset:0"]);
	});

	test("a peer reset before onReset subscription is parked, not dropped", () => {
		const { manager } = fakeManager({});
		const stream = new WasmStream(manager, 1, 9, false, true);
		stream._pushReset(7);

		const resets: number[] = [];
		stream.onReset((code) => resets.push(code));
		expect(resets).toEqual([7]);
	});

	test("a session end before subscription is parked as a session end, not a reset", () => {
		const { manager } = fakeManager({});
		const stream = new WasmStream(manager, 1, 9, false, true);
		stream._closeFromConnection();

		const seen: string[] = [];
		stream.onReset((code) => seen.push(`reset:${code}`));
		stream.onSessionEnded(() => seen.push("session ended"));
		expect(seen).toEqual(["session ended"]);
	});

	test("per-stream overflow resets an already-subscribed reset consumer synchronously", () => {
		const { manager } = fakeManager({
			maxQueuedBytesGlobal: 4,
			maxQueuedBytesPerSession: 4,
			maxQueuedBytesPerStream: 4,
		});
		const stream = new WasmStream(manager, 1, 9, false, true);
		const resets: number[] = [];
		stream.onReset((code) => resets.push(code));
		stream._pushData(new Uint8Array(4), false, testReservation(4));
		stream._pushData(new Uint8Array(1), false, testReservation(1));
		expect(resets).toEqual([0]);
	});

	test("WHATWG datagram and stream pulls hold then release the original reservation", async () => {
		const { manager } = fakeManager({
			maxQueuedBytesGlobal: 8,
			maxQueuedBytesPerSession: 8,
			maxQueuedBytesPerStream: 4,
		});
		const session = new WasmSession(manager, 1, 1n, 4);
		const facade = new WasmWebTransport(session);

		const datagramReservation = testReservation(4);
		session._pushDatagram(new Uint8Array([1, 2, 3, 4]), datagramReservation);
		expect(datagramReservation.released).toBe(false);
		const datagramReader = facade.datagrams.readable.getReader();
		const datagram = await readWithTimeout(
			datagramReader,
			100,
			"wasm limits datagram readable pull",
		);
		datagramReader.releaseLock();
		expect(datagram.value).toEqual(new Uint8Array([1, 2, 3, 4]));
		expect(datagramReservation.released).toBe(true);

		const incoming = new WasmStream(manager, 1, 22, false, true);
		const incomingReader = facade.incomingUnidirectionalStreams.getReader();
		const incomingRead = readWithTimeout(
			incomingReader,
			100,
			"wasm limits incoming stream outer pull",
		);
		session._pushIncomingStream(incoming);
		const inner = requireValue((await incomingRead).value, "incoming stream");
		incomingReader.releaseLock();
		const streamReservation = testReservation(4);
		incoming._pushData(new Uint8Array([5, 6, 7, 8]), false, streamReservation);
		expect(streamReservation.released).toBe(false);
		const innerReader = inner.getReader();
		const chunk = await readWithTimeout(
			innerReader,
			100,
			"wasm limits incoming stream payload pull",
		);
		innerReader.releaseLock();
		expect(chunk.value).toEqual(new Uint8Array([5, 6, 7, 8]));
		expect(streamReservation.released).toBe(true);
	});

	test("WHATWG stream resolves a pending read when a zero-byte FIN arrives", async () => {
		const { manager } = fakeManager();
		const session = new WasmSession(manager, 1, 1n, 1200);
		const facade = new WasmWebTransport(session);
		const incoming = new WasmStream(manager, 1, 23, false, true);
		const incomingReader = facade.incomingUnidirectionalStreams.getReader();
		const incomingRead = readWithTimeout(
			incomingReader,
			100,
			"wasm limits zero-byte fin outer pull",
		);
		session._pushIncomingStream(incoming);
		const readable = requireValue(
			(await incomingRead).value,
			"incoming stream",
		);
		incomingReader.releaseLock();
		const readableReader = readable.getReader();
		const pendingRead = readWithTimeout(
			readableReader,
			100,
			"wasm limits zero-byte fin pending pull",
		);

		const fin = testReservation(0);
		incoming._pushData(new Uint8Array(), true, fin);
		const result = await Promise.race([
			pendingRead,
			Bun.sleep(100).then(() => {
				throw new Error("zero-byte FIN did not settle pending read");
			}),
		]);
		expect(result).toEqual({ value: undefined, done: true });
		expect(fin.released).toBe(true);
	});

	test("zero-byte datagrams and stream chunks consume one logical queue unit", () => {
		const { manager, errors } = fakeManager({
			maxQueuedBytesGlobal: 1,
			maxQueuedBytesPerSession: 1,
			maxQueuedBytesPerStream: 1,
		});
		const session = new WasmSession(manager, 1, 1n, 1200);
		const firstDatagram = testReservation(0);
		const secondDatagram = testReservation(0);

		session._pushDatagram(new Uint8Array(), firstDatagram);
		expect(firstDatagram.released).toBe(false);
		session._pushDatagram(new Uint8Array(), secondDatagram);
		expect(secondDatagram.released).toBe(true);
		expect(errors[0]).toMatchObject({
			message: "E_QUEUE_FULL: maxQueuedBytesPerSession reached",
		});

		const stream = new WasmStream(manager, 1, 33, true, true);
		const firstChunk = testReservation(0);
		const secondChunk = testReservation(0);
		stream._pushData(new Uint8Array(), false, firstChunk);
		expect(firstChunk.released).toBe(false);
		stream._pushData(new Uint8Array(), false, secondChunk);
		expect(secondChunk.released).toBe(true);
		expect(errors[1]).toMatchObject({
			message: "E_QUEUE_FULL: maxQueuedBytesPerStream reached",
		});

		session._dropRetained();
		expect(firstDatagram.released).toBe(true);
		stream._dropRetained();
		expect(firstChunk.released).toBe(true);
	});

	test("zero-byte datagram pressure drops and counts the datagram without closing the session", async () => {
		const tokens = new Set([1, 2]);
		const events: Uint8Array[] = [];
		const manager = WasmTransportManager.create(
			fakeModuleWithHostTokens(tokens, events),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions({
				limits: {
					maxQueuedBytesGlobal: 1,
					maxQueuedBytesPerSession: 1,
					maxQueuedBytesPerStream: 1,
				},
			}),
		);
		const session = manager.connectClient("localhost");
		// Remap pending → sessionId 0 so demuxed datagrams hit this session.
		events.push(Uint8Array.of(2, 1, 0));
		manager.endpoint.pump();
		let retained: TestReservation | undefined;
		session.onDatagram(
			(_data, reservation) => {
				retained = reservation as TestReservation | undefined;
			},
			{ retainReservation: true },
		);
		// tag DATAGRAM | conn=1 | sessionId=0 | len=0 | hostToken
		events.push(
			new Uint8Array([3, 1, 0, 0, 1]),
			new Uint8Array([3, 1, 0, 0, 2]),
		);

		manager.endpoint.pump();
		let closed = false;
		void session.closed.then(() => {
			closed = true;
		});
		await Bun.sleep(50);
		expect(closed).toBe(false);
		expect(manager.metricsSnapshot().datagramsDropped).toBe(1);
		// The refused datagram's token is released at once; the delivered one
		// stays retained until the consumer releases it.
		expect(retained?.released).toBe(false);
		expect(tokens).toEqual(new Set([1]));
		retained?.release();
		expect(tokens.size).toBe(0);
		expect(manager.resourceSnapshot()).toMatchObject({
			hostReservationsActive: 0,
			hostQueuedBytesGlobal: 0,
			rustHostTokensActive: 0,
		});
		await manager.close();
	});

	test("configured backpressure timeout rejects a stalled write with a stable code", async () => {
		const { manager } = fakeManager({ backpressureTimeoutMs: 100 });
		const stream = new WasmStream(manager, 1, 31, false, false);
		const startedAt = performance.now();
		await expect(stream.writeAll(new Uint8Array([1]))).rejects.toMatchObject({
			code: "E_BACKPRESSURE_TIMEOUT",
		});
		// One millisecond for timer quantization.
		expect(performance.now() - startedAt).toBeGreaterThanOrEqual(99);
	});
});
