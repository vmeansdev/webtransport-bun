import { afterEach, describe, expect, test } from "bun:test";
import { connectWasm, createWasmServer } from "../../../src/wasm/api.js";
import type { WasmPayloadReservation } from "../../../src/wasm/manager/reservations.js";
import type { WasmSession } from "../../../src/wasm/session/session.js";
import { WasmStream } from "../../../src/wasm/session/stream.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

async function waitFor(check: () => boolean, ms = 3000): Promise<void> {
	const deadline = performance.now() + ms;
	while (!check() && performance.now() < deadline) await Bun.sleep(5);
	expect(check()).toBe(true);
}

/** A real WasmStream over a manager stub, so the test dispatches the events. */
function stubbedStream() {
	let charged = 0;
	const manager = {
		options: { limits: { maxQueuedBytesPerStream: 1000 } },
		endpoint: { streamStop() {}, streamReset() {} },
		_releaseStream() {},
		_reportResourceError() {},
	} as unknown as ConstructorParameters<typeof WasmStream>[0];
	const stream = new WasmStream(manager, 1, 7, true, true, null);
	const push = (bytes: number, fin = false) => {
		charged += bytes;
		let released = false;
		const reservation = {
			bytes,
			get released() {
				return released;
			},
			release() {
				if (released) return false;
				released = true;
				charged -= bytes;
				return true;
			},
		} as WasmPayloadReservation;
		stream._pushData(new Uint8Array(bytes), fin, reservation);
	};
	return { stream, push, charged: () => charged };
}

describe("wasm raw stream delivery after the receive half ended", () => {
	test("data dispatched after stop() is released, not buffered", () => {
		const { stream, push, charged } = stubbedStream();
		stream.stop(0);
		push(50);
		expect(charged()).toBe(0);
		let calls = 0;
		stream.onData(() => {
			calls += 1;
		});
		expect(calls).toBe(0);
	});

	test("stop() inside onData ends the replay of buffered data", () => {
		const { stream, push, charged } = stubbedStream();
		push(1);
		push(2);
		push(3, true);
		const received: number[] = [];
		stream.onData((data) => {
			received.push(data.length);
			stream.stop(0);
		});
		expect(received).toEqual([1]);
		expect(charged()).toBe(0);
	});

	test("a FIN dropped at session end is reported to a late subscriber", () => {
		const { stream, push, charged } = stubbedStream();
		push(2, true);
		stream._closeFromConnection();
		expect(charged()).toBe(0);
		let ended = 0;
		stream.onSessionEnded(() => {
			ended += 1;
		});
		expect(ended).toBe(1);
	});

	test("a FIN delivered before session end stays settled", () => {
		const { stream, push } = stubbedStream();
		const fins: boolean[] = [];
		let ended = 0;
		stream.onData((_data, fin) => {
			fins.push(fin);
		});
		stream.onSessionEnded(() => {
			ended += 1;
		});
		push(2, true);
		stream._closeFromConnection();
		expect(fins).toEqual([true]);
		expect(ended).toBe(0);
	});
});

describe("wasm raw stream delivery on the real engine", () => {
	const cleanups: Array<() => Promise<unknown>> = [];
	afterEach(async () => {
		for (const cleanup of cleanups.splice(0))
			await withTimeout(cleanup(), 3000, "raw delivery cleanup");
	});

	async function openPair() {
		const relay = new InMemoryRelay();
		const accepted: WasmSession[] = [];
		const server = createWasmServer(
			wasm,
			relay.endpoint({ address: "127.0.0.1", port: 4433 }),
			(session) => {
				accepted.push(session);
			},
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			{},
		);
		const { session, manager } = await connectWasm(
			wasm,
			relay.endpoint({ address: "127.0.0.1", port: 5544 }),
			"localhost",
			"127.0.0.1:5544",
			"127.0.0.1:4433",
		);
		cleanups.push(() => Promise.all([manager.close(), server.close()]));
		await withTimeout(session.ready, 3000, "raw delivery ready");
		await waitFor(() => accepted.length === 1);
		return { client: session, peer: accepted[0] as WasmSession };
	}

	test.skipIf(!wasmAvailable)(
		"stop() from a sibling's callback silences data already queued for the stream",
		async () => {
			const { client, peer } = await openPair();
			const incoming: WasmStream[] = [];
			peer.onIncomingStream((stream) => {
				incoming.push(stream);
			});
			const [filler, a, b] = [0, 1, 2].map(() => {
				const stream = client.createBidirectionalStream();
				stream.write(Uint8Array.of(0));
				return stream;
			}) as [WasmStream, WasmStream, WasmStream];
			await waitFor(() => incoming.length === 3);
			const [peerFiller, ...pair] = incoming as [WasmStream, ...WasmStream[]];

			let fillerBytes = 0;
			peerFiller.onData((data) => {
				fillerBytes += data.length;
			});
			// Whichever stream is dispatched first stops the other: the engine
			// does not fix the order.
			const calls = [0, 0];
			let armed = false;
			pair.forEach((stream, i) => {
				stream.onData(() => {
					if (!armed) return;
					calls[i] = (calls[i] ?? 0) + 1;
					pair[1 - i]?.stop(0);
				});
			});
			armed = true;
			// A full send window holds the two small writes back, so one packet
			// carries both and their events are queued together.
			filler.write(new Uint8Array(60_000));
			a.write(new Uint8Array(50));
			b.write(new Uint8Array(50));
			await waitFor(() => fillerBytes >= 60_000 && calls.some(Boolean));
			await Bun.sleep(50);
			expect(calls.toSorted()).toEqual([0, 1]);
		},
	);

	test.skipIf(!wasmAvailable)(
		"a throwing onIncomingStream callback still gets every queued stream once",
		async () => {
			const { client, peer } = await openPair();
			for (let i = 0; i < 3; i += 1)
				client.createBidirectionalStream().write(Uint8Array.of(i));
			await Bun.sleep(200);
			const seen: WasmStream[] = [];
			expect(() =>
				peer.onIncomingStream((stream) => {
					seen.push(stream);
					if (seen.length === 1) throw new Error("app callback");
				}),
			).toThrow("app callback");
			expect(seen.length).toBe(3);
			expect(new Set(seen).size).toBe(3);

			const again: WasmStream[] = [];
			peer.onIncomingStream((stream) => {
				again.push(stream);
			});
			expect(again).toEqual([]);
		},
	);

	test.skipIf(!wasmAvailable)(
		"every error of a repeatedly throwing onIncomingStream callback is reported",
		async () => {
			const { client, peer } = await openPair();
			for (let i = 0; i < 2; i += 1)
				client.createBidirectionalStream().write(Uint8Array.of(i));
			await Bun.sleep(200);
			let calls = 0;
			let caught: unknown;
			try {
				peer.onIncomingStream(() => {
					calls += 1;
					throw new Error(`app ${calls}`);
				});
			} catch (error) {
				caught = error;
			}
			expect(caught).toBeInstanceOf(AggregateError);
			expect(
				(caught as AggregateError).errors.map((e: Error) => e.message),
			).toEqual(["app 1", "app 2"]);
		},
	);
});
