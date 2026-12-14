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
test("WASM sink records stable internal errors on failed release", async () => {
	const { data, reader, stops } = fixture("wall");
	data(new Uint8Array(), false, {
		release() {
			throw Error("E_INTERNAL: injected failure");
		},
	});
	await Bun.sleep(0);
	expect(reader.next(10)).toMatchObject({ type: "error", code: "E_INTERNAL" });
	expect(stops()).toBe(1);
});
