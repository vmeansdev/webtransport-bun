import { expect, test } from "bun:test";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";

/**
 * Two endpoints that answer every packet keep the relay busy forever, as a
 * QUIC pair stuck in a packet storm does. Real sockets deliver packets as
 * macrotasks, so timers still fire; a relay delivering on microtasks starves
 * them, and every timer-bounded wait in a test (and the test runner's own
 * timeout) hangs instead of failing.
 */
for (const shape of ["fixed pair", "addressed endpoints"] as const) {
	test(`${shape}: a never-ending packet exchange does not starve timers`, async () => {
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
		let stop = false;
		a.onPacket((data) => {
			packets++;
			if (!stop) a.send(data, bAddr);
		});
		b.onPacket((data) => {
			packets++;
			if (!stop) b.send(data, aAddr);
		});
		a.send(Uint8Array.of(1), bAddr);
		const fired = await new Promise<boolean>((resolve) =>
			setTimeout(() => resolve(true), 20),
		);
		stop = true;
		expect(fired).toBe(true);
		expect(packets).toBeGreaterThan(1);
	}, 2_000);
}
