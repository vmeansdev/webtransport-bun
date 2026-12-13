import { describe, expect, test } from "bun:test";
import {
	normalizeWasmEndpointOptions,
	WasmStream,
	WasmTransportManager,
} from "../../../src/wasm/api.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	fakeModuleWithHostTokens,
	incomingQueueLength,
	requireValue,
	trackedStreamCount,
} from "../../helpers/wasm-limits-setup.js";

describe("wasm resource governor (Task 6 RED)", () => {
	test("manager close releases every retained host lease and repeated churn returns to zero", () => {
		for (let iteration = 0; iteration < 20; iteration += 1) {
			const tokens = new Set([1, 2]);
			const events: Uint8Array[] = [];
			const module = fakeModuleWithHostTokens(tokens, events);
			const releases: number[] = [];
			module.wt_release_host_reservation = (_eid: number, token: number) => {
				releases.push(token);
				return tokens.delete(token);
			};
			const relay = new InMemoryRelay();
			const options = normalizeWasmEndpointOptions({
				limits: {
					maxQueuedBytesGlobal: 8,
					maxQueuedBytesPerSession: 8,
					maxQueuedBytesPerStream: 4,
				},
			});
			const manager = WasmTransportManager.create(
				module,
				relay.a,
				false,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				null,
				options,
			);
			const session = manager.connectClient("localhost");
			// Establish session 0 before delivering real token-bearing events.
			events.push(
				Uint8Array.of(2, 1, 0),
				Uint8Array.of(3, 1, 0, 4, 9, 8, 7, 6, 1),
				Uint8Array.of(3, 1, 0, 4, 5, 4, 3, 2, 2),
			);
			manager.endpoint.pump();
			session._pushIncomingStream(
				new WasmStream(manager, 1, 100 + iteration, true, true),
			);
			expect(incomingQueueLength(session)).toBe(1);
			expect(manager.resourceSnapshot()).toMatchObject({
				hostReservationsActive: 2,
				rustHostTokensActive: 2,
				hostQueuedBytesGlobal: 8,
			});

			expect(releases).toEqual([]);
			manager.close();
			expect(releases.sort()).toEqual([1, 2]);
			expect(tokens.size).toBe(0);
			expect(incomingQueueLength(session)).toBe(0);
			expect(manager.resourceSnapshot()).toMatchObject({
				hostReservationsActive: 0,
				hostQueuedBytesGlobal: 0,
				rustQueuedBytesGlobal: 0,
			});
		}
	});

	test("failed host adoption drops datagram and stream payloads instead of delivering unaccounted bytes", () => {
		const options = normalizeWasmEndpointOptions({
			limits: {
				maxQueuedBytesGlobal: 4,
				maxQueuedBytesPerSession: 4,
				maxQueuedBytesPerStream: 4,
			},
		});

		const datagramTokens = new Set([1, 2]);
		const datagramEvents: Uint8Array[] = [];
		const datagramManager = WasmTransportManager.create(
			fakeModuleWithHostTokens(datagramTokens, datagramEvents),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			options,
		);
		const datagramSession = datagramManager.connectClient("localhost");
		// Budgets are per session: fill the one the datagram below belongs to.
		const datagramFiller = requireValue(
			datagramManager._adoptHostReservation(1, undefined, 1, 4, false, 0n),
			"datagram filler reservation",
		);
		let datagramsDelivered = 0;
		datagramSession.onDatagram(() => {
			datagramsDelivered += 1;
		});
		// Establish then DATAGRAM: tag|conn|sid|len|payload|token
		datagramEvents.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([3, 1, 0, 1, 7, 2]),
		);
		datagramManager.endpoint.pump();
		expect(datagramsDelivered).toBe(0);
		expect(datagramTokens.has(2)).toBe(false);
		datagramFiller.release();
		datagramManager.close();

		const streamTokens = new Set([1, 2]);
		const streamEvents: Uint8Array[] = [];
		const streamManager = WasmTransportManager.create(
			fakeModuleWithHostTokens(streamTokens, streamEvents),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			options,
		);
		const streamSession = streamManager.connectClient("localhost");
		const stream = streamSession.createBidirectionalStream();
		const streamFiller = requireValue(
			streamManager._adoptHostReservation(
				1,
				undefined,
				1,
				4,
				false,
				streamSession.sessionId,
			),
			"stream filler reservation",
		);
		let streamBytesDelivered = 0;
		stream.onData((data) => {
			streamBytesDelivered += data.length;
		});
		streamEvents.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([6, 1, 0, 0, 1, 9, 2]),
		);
		streamManager.endpoint.pump();
		expect(streamBytesDelivered).toBe(0);
		expect(streamTokens.has(2)).toBe(false);
		streamFiller.release();
		streamManager.close();
	});

	test("failed stream host adoption fails the stream closed and releases the token exactly once", () => {
		const tokens = new Set([1, 2]);
		const releases: number[] = [];
		const originalDelete = tokens.delete.bind(tokens);
		tokens.delete = (token: number) => {
			releases.push(token);
			return originalDelete(token);
		};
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
					maxQueuedBytesGlobal: 4,
					maxQueuedBytesPerSession: 4,
					maxQueuedBytesPerStream: 4,
				},
			}),
		);
		const session = manager.connectClient("localhost");
		const stream = session.createBidirectionalStream();
		const filler = requireValue(
			manager._adoptHostReservation(
				1,
				undefined,
				1,
				4,
				false,
				session.sessionId,
			),
			"filler reservation",
		);
		const resets: number[] = [];
		stream.onReset((code) => resets.push(code));
		// stream-data for handle 0 carrying token 2; adoption fails against the
		// exhausted budget. The recv half must fail CLOSED (stop + reset) rather
		// than silently dropping the bytes and leaving the stream readable.
		events.push(new Uint8Array([6, 1, 0, 0, 1, 9, 2]));
		manager.endpoint.pump();
		expect(resets).toEqual([0]);
		expect(releases.filter((token) => token === 2)).toEqual([2]);
		filler.release();
		manager.close();
	});

	test("throwing consumer on a fin payload still releases the stream handle", () => {
		const tokens = new Set([1]);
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
					maxQueuedBytesGlobal: 4,
					maxQueuedBytesPerSession: 4,
					maxQueuedBytesPerStream: 4,
				},
			}),
		);
		manager.onCallbackError = () => {};
		const session = manager.connectClient("localhost");
		let sawFin = false;
		session.onIncomingStream((stream) => {
			stream.onData((_data, fin) => {
				sawFin = fin;
				throw new Error("consumer failed");
			});
		});
		// Establish, then uni stream 9 + fin'd payload carrying token 1. The
		// throwing callback must not skip the fin bookkeeping that releases the
		// handle from the manager's stream map.
		// STREAM_OPENED: tag|conn|sessionId|stream|bidi
		events.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([5, 1, 0, 9, 0]),
			new Uint8Array([6, 1, 9, 1, 1, 8, 1]),
		);
		manager.endpoint.pump();
		expect(sawFin).toBe(true);
		expect(tokens.size).toBe(0);
		expect(trackedStreamCount(manager)).toBe(0);
		manager.close();
	});

	test("a second close() keeps the first close's resource snapshot", () => {
		const tokens = new Set([7]);
		const manager = WasmTransportManager.create(
			fakeModuleWithHostTokens(tokens),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions(),
		);
		manager.connectClient("localhost");
		manager.close();
		const first = manager.resourceSnapshot();
		expect(first.rustHostTokensActive).toBe(1);
		manager.close();
		expect(manager.resourceSnapshot()).toEqual(first);
	});

	test("a throwing transport close is reported and rejects the shared promise", async () => {
		const tokens = new Set([7]);
		const manager = WasmTransportManager.create(
			fakeModuleWithHostTokens(tokens),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions(),
		);
		const reported: unknown[] = [];
		manager.onCallbackError = (error) => reported.push(error);
		manager.connectClient("localhost");
		let transportClosed = false;
		manager.ownTransport({
			send() {},
			onPacket() {},
			close() {
				transportClosed = true;
				throw new Error("transport close failed");
			},
		} as unknown as UdpTransport);

		const closed = manager.close();
		expect(transportClosed).toBe(true);
		expect(manager.close()).toBe(closed);
		await expect(closed).rejects.toMatchObject({ code: "E_INTERNAL" });
		expect(reported.length).toBe(1);
		expect(String(reported[0])).toContain("transport close failed");
	});

	test("throwing retained callbacks release mirrored host and Rust reservations", () => {
		const options = normalizeWasmEndpointOptions({
			limits: {
				maxQueuedBytesGlobal: 4,
				maxQueuedBytesPerSession: 4,
				maxQueuedBytesPerStream: 4,
			},
		});

		const datagramTokens = new Set([1]);
		const datagramEvents: Uint8Array[] = [];
		const datagramManager = WasmTransportManager.create(
			fakeModuleWithHostTokens(datagramTokens, datagramEvents),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			options,
		);
		const datagramErrors: unknown[] = [];
		datagramManager.onCallbackError = (err) => {
			datagramErrors.push(err);
		};
		const datagramSession = datagramManager.connectClient("localhost");
		datagramSession.onDatagram(
			() => {
				throw new Error("consumer failed");
			},
			{ retainReservation: true },
		);
		datagramEvents.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([3, 1, 0, 1, 7, 1]),
		);
		datagramManager.endpoint.pump();
		expect(datagramErrors).toHaveLength(1);
		expect(String(datagramErrors[0])).toContain("consumer failed");
		expect(datagramTokens.size).toBe(0);
		expect(datagramManager.resourceSnapshot()).toMatchObject({
			hostReservationsActive: 0,
			hostQueuedBytesGlobal: 0,
			rustHostTokensActive: 0,
		});
		datagramManager.close();

		const streamTokens = new Set([1]);
		const streamEvents: Uint8Array[] = [];
		const streamManager = WasmTransportManager.create(
			fakeModuleWithHostTokens(streamTokens, streamEvents),
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			options,
		);
		const streamErrors: unknown[] = [];
		streamManager.onCallbackError = (err) => {
			streamErrors.push(err);
		};
		const streamSession = streamManager.connectClient("localhost");
		streamSession.onIncomingStream((stream) => {
			stream.onData(
				() => {
					throw new Error("consumer failed");
				},
				{ retainReservation: true },
			);
		});
		streamEvents.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([5, 1, 0, 9, 1]),
			new Uint8Array([6, 1, 9, 0, 1, 8, 1]),
		);
		streamManager.endpoint.pump();
		expect(streamErrors).toHaveLength(1);
		expect(String(streamErrors[0])).toContain("consumer failed");
		expect(streamTokens.size).toBe(0);
		expect(streamManager.resourceSnapshot()).toMatchObject({
			hostReservationsActive: 0,
			hostQueuedBytesGlobal: 0,
			rustHostTokensActive: 0,
		});
		streamManager.close();
	});
});
