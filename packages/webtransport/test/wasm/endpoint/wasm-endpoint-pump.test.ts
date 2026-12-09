import { describe, expect, test } from "bun:test";
import { EndpointPump } from "../../../src/wasm/endpoint/endpoint-pump.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint-types.js";
import type {
	UdpAddr,
	UdpTransport,
} from "../../../src/wasm/transport/wasm-relay.js";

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
});
