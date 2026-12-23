import { describe, expect, test } from "bun:test";
import { EndpointPump } from "../../../src/wasm/endpoint/endpoint-pump.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint-types.js";
import type {
	UdpAddr,
	UdpTransport,
} from "../../../src/wasm/transport/wasm-relay.js";
import { sleep, withTimeout } from "../../helpers/harness.js";

const ENCODER = new TextEncoder();

function transmitRecord(dest: string, pkt: Uint8Array): Uint8Array {
	const d = ENCODER.encode(dest);
	const out = new Uint8Array(1 + d.length + 4 + pkt.length);
	out[0] = d.length;
	out.set(d, 1);
	new DataView(out.buffer).setUint32(1 + d.length, pkt.length, true);
	out.set(pkt, 1 + d.length + 4);
	return out;
}

function fakeUdp() {
	const sent: Array<{ data: Uint8Array; dest: UdpAddr }> = [];
	const udp: UdpTransport = {
		send: (data, dest) => {
			sent.push({ data: data.slice(), dest });
		},
		onPacket: () => {},
	};
	return { udp, sent };
}

function makePump(wasm: Partial<WasmModule>, udp: UdpTransport) {
	return new EndpointPump(wasm as WasmModule, udp, 7, {}, () => null);
}

function withTimerTracking(body: (armed: Set<unknown>) => void): void {
	const realSet = globalThis.setTimeout;
	const realClear = globalThis.clearTimeout;
	const armed = new Set<unknown>();
	globalThis.setTimeout = ((fn: () => void, ms?: number) => {
		const id = realSet(fn, ms);
		armed.add(id);
		return id;
	}) as unknown as typeof setTimeout;
	globalThis.clearTimeout = ((id: Parameters<typeof clearTimeout>[0]) => {
		armed.delete(id);
		realClear(id);
	}) as typeof clearTimeout;
	try {
		body(armed);
	} finally {
		globalThis.setTimeout = realSet;
		globalThis.clearTimeout = realClear;
		for (const id of armed) realClear(id as Parameters<typeof clearTimeout>[0]);
	}
}

describe("wasm EndpointPump", () => {
	test("pump requested during a pass re-runs once afterwards without nesting", () => {
		const { udp, sent } = fakeUdp();
		let depth = 0;
		let maxDepth = 0;
		let passes = 0;
		let pump: () => void = () => {};
		const wasm: Partial<WasmModule> = {
			wt_poll_transmits: () => {
				passes += 1;
				depth += 1;
				maxDepth = Math.max(maxDepth, depth);
				try {
					if (passes === 1) {
						pump();
						return new Uint8Array(0);
					}
					return transmitRecord("127.0.0.1:4433", Uint8Array.of(9, 8, 7));
				} finally {
					depth -= 1;
				}
			},
			wt_poll_event: () => undefined as never,
			wt_next_timeout_ms: () => -1,
		};
		const endpoint = makePump(wasm, udp);
		pump = () => endpoint.pump();

		endpoint.pump();

		expect(passes).toBe(2);
		expect(maxDepth).toBe(1);
		expect(sent).toHaveLength(1);
		expect(Array.from(sent[0]?.data ?? [])).toEqual([9, 8, 7]);
		expect(sent[0]?.dest).toEqual({ address: "127.0.0.1", port: 4433 });
	});

	test("close leaves no armed timer and later pumps do nothing", () => {
		withTimerTracking((armed) => {
			const { udp } = fakeUdp();
			const calls: string[] = [];
			const wasm: Partial<WasmModule> = {
				wt_poll_transmits: () => {
					calls.push("poll");
					return new Uint8Array(0);
				},
				wt_poll_event: () => undefined as never,
				wt_next_timeout_ms: () => 60_000,
				wt_close_all: () => {
					calls.push("close_all");
				},
				wt_close_endpoint: () => {
					calls.push("close_endpoint");
				},
			};
			const endpoint = makePump(wasm, udp);

			endpoint.pump();
			expect(armed.size).toBe(1);

			endpoint.beginClose();
			endpoint.finishClose();
			expect(armed.size).toBe(0);

			const before = calls.length;
			endpoint.pump();
			expect(calls).toHaveLength(before);
			expect(armed.size).toBe(0);
			expect(calls.at(-1)).toBe("close_endpoint");
		});
	});

	describe("parked writers", () => {
		const idleWasm: Partial<WasmModule> = {
			wt_poll_transmits: () => new Uint8Array(0),
			wt_poll_event: () => undefined as never,
			wt_next_timeout_ms: () => -1,
			wt_close_all: () => {},
			wt_close_endpoint: () => {},
		};

		/** Park `count` writers; `woken` lists them in the order they woke. */
		function park(endpoint: EndpointPump, count: number, maxMs = 10_000) {
			const woken: number[] = [];
			const waits = Array.from({ length: count }, (_, i) =>
				endpoint.waitForProgress(maxMs, i).then(() => {
					woken.push(i);
				}),
			);
			return { woken, waits };
		}

		test("a pump that may have made progress wakes only the oldest parked writer", async () => {
			const endpoint = makePump(idleWasm, fakeUdp().udp);
			const { woken, waits } = park(endpoint, 3);

			endpoint.pump();
			await sleep(0);
			// Waking all three made every parked writer retry on every pump:
			// 64 writers cost about 320k zero-byte writes for 16 MiB (T5).
			expect(woken).toEqual([0]);

			endpoint.pump(false);
			await sleep(0);
			expect(woken).toEqual([0]);

			endpoint.pump();
			endpoint.pump();
			await sleep(0);
			expect(woken).toEqual([0, 1, 2]);
			await withTimeout(Promise.all(waits), 1000, "parked writers");
			endpoint.finishClose();
		});

		test("a writer whose wait timed out leaves the queue", async () => {
			const endpoint = makePump(idleWasm, fakeUdp().udp);
			const early = park(endpoint, 1, 5);
			const late = park(endpoint, 1);
			await withTimeout(early.waits[0]!, 1000, "timed-out wait");

			endpoint.pump();
			await sleep(0);
			expect(late.woken).toEqual([0]);
			endpoint.finishClose();
		});

		test("a writer that got bytes in later parks behind one that did not", async () => {
			const endpoint = makePump(idleWasm, fakeUdp().udp);
			const woken: string[] = [];
			const recent = endpoint.waitForProgress(10_000, 20).then(() => {
				woken.push("recent");
			});
			const starved = endpoint.waitForProgress(10_000, 10).then(() => {
				woken.push("starved");
			});

			endpoint.pump();
			await sleep(0);
			expect(woken).toEqual(["starved"]);
			endpoint.finishClose();
			await withTimeout(Promise.all([recent, starved]), 1000, "parked writers");
		});

		test("a writer woken by its own timer keeps its place", async () => {
			const endpoint = makePump(idleWasm, fakeUdp().udp);
			const woken: string[] = [];
			await withTimeout(
				endpoint.waitForProgress(5, 10),
				1000,
				"first wait times out",
			);
			const later = endpoint.waitForProgress(10_000, 20).then(() => {
				woken.push("later");
			});
			// The timed-out writer got nothing and parks again with its old mark.
			// Sent to the back, a slow path let the writers behind it in first
			// on every grant until its write timed out (T5).
			const first = endpoint.waitForProgress(10_000, 10).then(() => {
				woken.push("first");
			});

			endpoint.pump();
			await sleep(0);
			expect(woken).toEqual(["first"]);
			endpoint.finishClose();
			await withTimeout(Promise.all([later, first]), 1000, "parked writers");
		});

		test("close wakes every parked writer", async () => {
			const endpoint = makePump(idleWasm, fakeUdp().udp);
			const { woken, waits } = park(endpoint, 3);
			endpoint.finishClose();
			await withTimeout(Promise.all(waits), 1000, "parked writers");
			expect(woken).toEqual([0, 1, 2]);
		});
	});
});

test("only successful token releases drive progress and close flushes held releases before freeing", () => {
	for (const explicit of [true, false]) {
		const { udp } = fakeUdp();
		const calls: string[] = [];
		const pump = makePump(
			{
				wt_release_host_reservation: (id, token) => {
					calls.push("release " + id + " " + token);
					return token !== 2;
				},
				wt_poll_transmits: () => {
					calls.push("flush");
					return new Uint8Array(0);
				},
				wt_poll_event: () => undefined as never,
				wt_next_timeout_ms: () => -1,
				wt_close_all: (id, code) => {
					calls.push("close " + id + " " + code);
				},
				wt_close_endpoint: (id) => {
					calls.push("free " + id);
				},
			},
			udp,
		);
		expect(pump.releaseHostReservation(0)).toBe(false);
		expect(pump.releaseHostReservation(2)).toBe(false);
		expect(calls).toEqual(["release 7 2"]);
		expect(pump.releaseHostReservation(3)).toBe(true);
		expect(calls.slice(1, 3)).toEqual(["release 7 3", "flush"]);
		calls.length = 0;
		pump.holdReleases();
		expect(pump.releaseHostReservation(4)).toBe(true);
		pump.holdReleases();
		expect(pump.releaseHostReservation(5)).toBe(true);
		expect(calls).toEqual([]);
		if (explicit) {
			pump.beginClose();
			pump.beginClose();
		}
		pump.finishClose();
		pump.finishClose();
		pump.beginClose();
		expect(pump.releaseHostReservation(6)).toBe(false);
		expect(calls.slice(0, 4)).toEqual([
			"close 7 0",
			"release 7 4",
			"release 7 5",
			"flush",
		]);
		expect(calls.filter((c) => c !== "flush")).toEqual([
			"close 7 0",
			"release 7 4",
			"release 7 5",
			"free 7",
		]);
		expect(calls.at(-1)).toBe("free 7");
	}
});
