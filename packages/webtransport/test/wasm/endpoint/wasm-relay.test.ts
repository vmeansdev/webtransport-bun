import { expect, test } from "bun:test";
import {
	InMemoryRelay,
	type UdpAddr,
} from "../../../src/wasm/transport/wasm-relay.js";

import { withTimeout } from "../../helpers/harness.js";

for (const route of ["a to b", "b to a", "addressed"] as const) {
	for (const kind of ["Buffer", "Uint8Array"]) {
		test(`${route}: relay owns the offset ${kind} packet before returning`, async () => {
			const relay = new InMemoryRelay();
			const source = {
				address: "127.0.0.1",
				port: route === "a to b" ? 4433 : route === "b to a" ? 5544 : 81,
			};
			const expectedSource = { ...source };
			const dest = { address: "127.0.0.1", port: 82 };
			const [sender, receiver] =
				route === "addressed"
					? [relay.endpoint(source), relay.endpoint(dest)]
					: route === "a to b"
						? [relay.a, relay.b]
						: [relay.b, relay.a];
			let delivered = false;
			const received = new Promise<{ data: Uint8Array; from: UdpAddr }>(
				(resolve) => {
					receiver.onPacket((data, from) => {
						delivered = true;
						resolve({ data, from });
					});
				},
			);
			const bytes = [99, 1, 2, 98];
			const storage =
				kind === "Buffer" ? Buffer.from(bytes) : Uint8Array.from(bytes);
			const packet = storage.subarray(1, 3);
			sender.send(packet, dest);
			packet[0] = 42;
			await Promise.resolve();
			expect(delivered).toBe(false);
			const { data, from } = await withTimeout(
				received,
				1000,
				"packet delivery",
			);
			expect(Array.from(data)).toEqual([1, 2]);
			expect(from, "original relay source").toEqual(expectedSource);
			data[1] = 43;
			expect(Array.from(storage)).toEqual([99, 42, 2, 98]);
		});
	}
}

/**
 * Two endpoints that answer every packet keep the relay busy forever, as a
 * QUIC pair stuck in a packet storm does. Real sockets deliver packets as
 * macrotasks, so timers still fire; a relay delivering on microtasks starves
 * them, and every timer-bounded wait in a test (and the test runner's own
 * timeout) hangs instead of failing.
 */
for (const shape of ["fixed pair", "addressed endpoints"] as const) {
	test(`${shape}: a sustained packet exchange does not starve timers`, async () => {
		const relay = new InMemoryRelay();
		const [a, b] =
			shape === "fixed pair"
				? [relay.a, relay.b]
				: [
						relay.endpoint({ address: "127.0.0.1", port: 1 }),
						relay.endpoint({ address: "127.0.0.1", port: 2 }),
					];
		const aAddr = { address: "127.0.0.1", port: 1 };
		const bAddr = { address: "127.0.0.1", port: 2 };
		let packets = 0;
		const roundTrip = Promise.withResolvers<void>();
		const resumed = Promise.withResolvers<void>();
		let timerFired = false;
		// Even a microtask-only mutant must terminate without running a timer.
		const maxPackets = 100_000;
		let stop = false;
		a.onPacket((data) => {
			packets++;
			if (packets === 2) roundTrip.resolve();
			if (timerFired) resumed.resolve();
			if (!stop && packets < maxPackets) a.send(data, bAddr);
		});
		b.onPacket((data) => {
			packets++;
			if (!stop && packets < maxPackets) b.send(data, aAddr);
		});
		a.send(Uint8Array.of(1), bAddr);
		try {
			await withTimeout(roundTrip.promise, 1000, "first packet exchange");
			// The reply to packet two was enqueued before this turn.
			await withTimeout(
				new Promise<void>((resolve) => setImmediate(resolve)),
				500,
				"relay turn",
			);
			expect(packets, "exchange continues beyond first return").toBeGreaterThan(
				2,
			);
			await Bun.sleep(10);
			expect(packets).toBeLessThan(maxPackets);
			const atTimer = packets;
			timerFired = true;
			await withTimeout(resumed.promise, 500, "relay continues after timer");
			expect(packets).toBeGreaterThan(atTimer);
		} finally {
			stop = true;
		}
		expect(packets).toBeLessThan(maxPackets);
		expect(packets).toBeGreaterThan(2);
	}, 2_000);
}
