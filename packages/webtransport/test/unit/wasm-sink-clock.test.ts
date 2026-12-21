import { expect, test } from "bun:test";
import {
	openWasmReadSink,
	type WasmSinkStream,
} from "../../src/sink/wasm-sink.js";
import { SinkReader } from "../../src/sink-reader.js";

function fixture(clock: "wall" | "monotonic") {
	let data!: Parameters<WasmSinkStream["onData"]>[0];
	let stops = 0;
	const handle = openWasmReadSink(
		{
			onData(cb) {
				data = cb;
			},
			onReset() {},
			onSessionEnded() {},
			pause() {},
			resume() {},
			stop() {
				stops++;
			},
		},
		{ clock, ringBytes: 1024 },
	);
	return {
		data,
		handle,
		reader: new SinkReader(handle.descriptor, handle.buffer, { copy: true }),
		stops: () => stops,
	};
}

for (const clock of ["wall", "monotonic"] as const)
	test(
		"WASM sink writes and closes in the requested " + clock + " domain",
		async () => {
			const now = () =>
				clock === "wall"
					? BigInt(Date.now()) * 1000000n
					: BigInt(Math.floor(performance.now() * 1e6));
			const { data, handle, reader, stops } = fixture(clock);
			expect(handle.descriptor.clock).toBe(clock);
			const start = now();
			let released = 0;
			data(Uint8Array.of(7, 8), false, {
				release() {
					released++;
				},
			});
			await Bun.sleep(0);
			const end = now();
			const item = reader.next(10);
			expect(item?.payload).toEqual(Uint8Array.of(7, 8));
			expect(item?.timestampNs).toBeGreaterThanOrEqual(start);
			expect(item?.timestampNs).toBeLessThanOrEqual(end);
			expect(released).toBe(1);
			await handle.close();
			await handle.close();
			expect(reader.next(10)).toMatchObject({
				type: "error",
				code: "E_SINK_CLOSED",
				streamOffset: 2n,
			});
			expect(stops()).toBe(1);
			data(Uint8Array.of(9), false, {
				release() {
					released++;
				},
			});
			expect(released).toBe(2);
			expect(handle.stats()).toMatchObject({
				state: "closed",
				records: 1,
				bytesIn: 2,
			});
		},
	);
for (const [fin, reason] of [
	[false, "E_INTERNAL: injected failure"],
	[false, "E_TLS: injected failure"],
	[false, "unexpected failure"],
	[true, "release at FIN"],
] as const)
	test(
		"WASM sink records stable internal errors on failed release " + reason,
		async () => {
			const { data, reader, stops } = fixture("wall");
			data(new Uint8Array(), fin, {
				release() {
					throw Error(reason);
				},
			});
			await Bun.sleep(0);
			expect(
				reader.next(10),
				"failed release overrides FIN and normalizes arbitrary errors",
			).toMatchObject({ type: "error", code: "E_INTERNAL" });
			expect(stops()).toBe(1);
		},
	);

test("WASM sink preserves terminal and releases every queued reservation on failure", async () => {
	const { data, reader, handle, stops } = fixture("wall");
	const calls: number[] = [];
	const reservation = (id: number) => ({
		release() {
			calls.push(id);
			if (id !== 3) throw new Error("release failure");
		},
	});
	data(Uint8Array.of(42), false, reservation(1));
	data(Uint8Array.of(43), false, reservation(2));
	data(Uint8Array.of(44), false, reservation(3));
	await Bun.sleep(0);
	expect(calls, "attempt every queued release").toEqual([1, 2, 3]);
	expect(reader.next(10)?.payload).toEqual(Uint8Array.of(42));
	expect(reader.next(10)).toMatchObject({
		type: "error",
		code: "E_INTERNAL",
		streamOffset: 1n,
	});
	expect(stops()).toBe(1);
	expect(
		() => data(Uint8Array.of(45), false, reservation(4)),
		"late release cannot reopen the terminal",
	).not.toThrow();
	expect(calls).toEqual([1, 2, 3, 4]);
	expect(handle.stats()).toMatchObject({
		state: "error",
		bytesIn: 1,
		records: 1,
	});
	await handle.close();
	expect(stops()).toBe(1);
});
