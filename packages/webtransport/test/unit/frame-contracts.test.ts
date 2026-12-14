import { expect, test } from "bun:test";
import {
	FrameCutter,
	wasmRingFlags,
} from "../../src/sink/sink-frame-cutter.js";

const defaults = {
	headerBytes: 1,
	lengthWidth: 1 as const,
	lengthOffset: 0,
	maxFrameBytes: 4,
};
test("sink flags and default framing follow layout v1", () => {
	for (let bits = 0; bits < 8; bits++)
		expect(
			wasmRingFlags(
				bits & 1 ? defaults : null,
				Boolean(bits & 2),
				Boolean(bits & 4),
			),
		).toBe(8 + bits);
	const cutter = new FrameCutter(defaults);
	expect(cutter.push(Uint8Array.of(1, 2, 7, 3, 8))).toEqual([
		Uint8Array.of(1),
		Uint8Array.of(2, 7),
	]);
	expect(cutter.pendingBytes).toBe(2);
	expect(cutter.push(Uint8Array.of(9))).toEqual([Uint8Array.of(3, 8, 9)]);
});
test("reject malformed frame layouts before accepting input", () => {
	for (const bad of [
		{ headerBytes: 0 },
		{ headerBytes: 65, maxFrameBytes: 65 },
		{ lengthWidth: 3 },
		{ lengthOffset: 1 },
		{ maxFrameBytes: 0 },
	]) {
		expect(() => new FrameCutter({ ...defaults, ...bad } as never)).toThrow(
			/E_SINK_BAD_OPTIONS/,
		);
	}
	expect(
		new FrameCutter({
			...defaults,
			headerBytes: 64,
			lengthOffset: 63,
			maxFrameBytes: 64,
		}).pendingBytes,
	).toBe(0);
});
for (const width of [1, 2, 4, 8] as const)
	for (const endian of ["le", "be"] as const)
		for (const includes of [true, false]) {
			test(`frame width ${width} ${endian} header included ${includes} at every split`, () => {
				const header = width + 1,
					total = header + 3;
				const config = {
					headerBytes: header,
					lengthWidth: width,
					lengthOffset: 1,
					endianness: endian,
					lengthIncludesHeader: includes,
					maxFrameBytes: total,
				};
				const frame = new Uint8Array(total);
				frame[0] = 0xed;
				const low = endian === "le" ? 1 : width;
				frame[low] = includes ? total : 3;
				frame.set([1, 2, 3], header);
				const second = frame.slice();
				second.set([4, 5, 6], header);
				const wire = new Uint8Array([...frame, ...second]);
				for (let split = 0; split <= wire.length; split++) {
					const cutter = new FrameCutter(config);
					const prefix = cutter.push(wire.subarray(0, split));
					expect(prefix.length).toBe(Math.floor(split / total));
					expect(cutter.pendingBytes).toBe(split % total);
					expect(cutter.push(new Uint8Array())).toEqual([]);
					expect([...prefix, ...cutter.push(wire.subarray(split))]).toEqual([
						frame,
						second,
					]);
					expect(cutter.pendingBytes).toBe(0);
				}
				const invalid = frame.slice();
				invalid[low] = includes ? total + 1 : 4;
				expect(() => new FrameCutter(config).push(invalid)).toThrow(
					/E_SINK_FRAME_FAULT/,
				);
				invalid[low] = 0;
				if (includes)
					expect(() => new FrameCutter(config).push(invalid)).toThrow(
						/E_SINK_FRAME_FAULT/,
					);
				else
					expect(
						new FrameCutter(config).push(invalid.slice(0, header)),
					).toEqual([invalid.slice(0, header)]);
			});
		}
