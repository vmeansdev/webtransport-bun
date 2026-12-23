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

	test("failed host adoption drops datagram and stream payloads instead of delivering unaccounted bytes", async () => {
		const options = normalizeWasmEndpointOptions({
			limits: {
				maxQueuedBytesGlobal: 8,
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
		const datagramsDelivered: number[][] = [];
		datagramSession.onDatagram((data) => {
			datagramsDelivered.push([...data]);
		});
		// Establish then DATAGRAM: tag|conn|sid|len|payload|token
		datagramEvents.push(
			Uint8Array.of(2, 1, 0),
			new Uint8Array([3, 1, 0, 1, 7, 2]),
		);
		datagramManager.endpoint.pump();
		expect(datagramsDelivered).toEqual([]);
		expect(datagramTokens).toEqual(new Set([1]));
		datagramFiller.release();
		datagramTokens.add(3);
		datagramEvents.push(Uint8Array.of(3, 1, 0, 1, 8, 3));
		datagramManager.endpoint.pump();
		expect(
			datagramsDelivered,
			"datagram delivery recovers after release",
		).toEqual([[8]]);
		await datagramManager.close();
		expect(datagramTokens.size).toBe(0);

		const streamTokens = new Set([1, 2, 3]);
		const streamEvents: Uint8Array[] = [];
		const streamModule = fakeModuleWithHostTokens(streamTokens, streamEvents);
		streamModule.wt_open_stream = () => 17;
		const streamManager = WasmTransportManager.create(
			streamModule,
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			options,
		);
		const streamSession = streamManager.connectClient("localhost");
		streamEvents.push(Uint8Array.of(2, 1, 0));
		streamManager.endpoint.pump();
		const stream = streamSession.createBidirectionalStream();
		const delivered: number[][] = [];
		stream.onData((data) => delivered.push([...data]));
		streamEvents.push(Uint8Array.of(6, 1, 17, 0, 1, 8, 3));
		streamManager.endpoint.pump();
		expect(delivered, "live stream accepts pre-pressure payload").toEqual([
			[8],
		]);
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
		streamEvents.push(Uint8Array.of(6, 1, 17, 0, 1, 9, 2));
		streamManager.endpoint.pump();
		expect(delivered, "stream pressure excludes refused bytes").toEqual([[8]]);
		expect(streamTokens).toEqual(new Set([1]));
		streamFiller.release();
		await streamManager.close();
		expect(streamTokens.size).toBe(0);
	});

	test("failed stream host adoption fails the stream closed and releases the token exactly once", async () => {
		const tokens = new Set([1, 2]);
		const releases: number[] = [];
		const events: Uint8Array[] = [];
		const module = fakeModuleWithHostTokens(tokens, events);
		module.wt_open_stream = () => 23;
		module.wt_release_host_reservation = (_, token) => {
			releases.push(token);
			return tokens.delete(token);
		};
		const operations: [string, number, number][] = [];
		module.wt_stream_stop = (_, handle, code) =>
			operations.push(["stop", handle, code]);
		module.wt_stream_reset = (_, handle, code) =>
			operations.push(["reset", handle, code]);
		const manager = WasmTransportManager.create(
			module,
			new InMemoryRelay().a,
			false,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions({
				limits: {
					maxQueuedBytesGlobal: 8,
					maxQueuedBytesPerSession: 4,
					maxQueuedBytesPerStream: 4,
				},
			}),
		);
		const session = manager.connectClient("localhost");
		events.push(Uint8Array.of(2, 1, 0));
		manager.endpoint.pump();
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
		// The receive half stops the peer and reports a local reset. The
		// independent send half must not send RESET_STREAM.
		events.push(Uint8Array.of(6, 1, 23, 0, 1, 9, 2));
		manager.endpoint.pump();
		expect(operations, "inbound pressure stops only the receive half").toEqual([
			["stop", 23, 0],
		]);
		expect(resets).toEqual([0]);
		expect(releases, "adoption returns only refused token").toEqual([2]);
		filler.release();
		await manager.close();
		expect(releases, "close does not return tokens twice").toEqual([2, 1]);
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

	test("a second close() keeps the first close's resource snapshot", async () => {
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
		await manager.close();
		const first = { ...manager.resourceSnapshot() };
		expect(first.rustHostTokensActive).toBe(1);
		// Any recapture would now see a different engine state.
		let reads = 0;
		manager.endpoint.governorSnapshot = () => {
			reads += 1;
			return JSON.stringify({ queuedBytesGlobal: 0, hostTokensActive: 0 });
		};
		await manager.close();
		expect(
			manager.resourceSnapshot(),
			"second close preserves captured balances",
		).toEqual(first);
		expect(reads, "closed manager never recaptures engine gauges").toBe(0);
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
