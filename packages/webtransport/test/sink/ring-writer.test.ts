import { expect, test } from "bun:test";
import { RingWriter } from "../../src/sink/sink-ring-writer.js";

// Independent little-endian layout from RFC_STREAM_SINK §4.
function fixture(drop = false) {
	const sab = new SharedArrayBuffer(192 + 1024);
	const writer = new RingWriter(sab, 1024, drop ? 2 : 0, drop);
	const view = new DataView(sab);
	const word = (offset: number) => view.getUint32(offset, true);
	const wide = (offset: number) => view.getBigUint64(offset, true);
	function consume(bytes: number) {
		Atomics.store(new Int32Array(sab), 128 / 4, bytes);
	}
	const push = (size: number, offset = 0n) =>
		writer.push(1, 11n, offset, new Uint8Array(size).fill(42));
	function fill() {
		for (let i = 0; i < 3; i++)
			expect(push(224, BigInt(i * 224))).toBe("written");
		expect(push(96, 672n)).toBe("written");
		expect(writer.fill()).toBe(896);
	}
	return { writer, push, fill, consume, view, word, wide };
}

test("ring header and size checks follow layout version 1", () => {
	const { writer, push, word } = fixture();
	expect([0, 4, 8, 12, 16].map(word)).toEqual([0x5754534b, 1, 1024, 0, 192]);
	expect(writer.capacity).toBe(1024);
	expect(writer.state()).toBe(0);
	for (const capacity of [512, 1025, 2 ** 31])
		expect(
			() => new RingWriter(new SharedArrayBuffer(1216), capacity, 0, false),
		).toThrow(/^E_SINK_BAD_OPTIONS: /);
	expect(
		() => new RingWriter(new SharedArrayBuffer(1215), 1024, 0, false),
	).toThrow(/^E_SINK_BAD_BUFFER: /);
	expect(() => push(225)).toThrow(/^E_SINK_OVERSIZED: /);
	expect(() => writer.pushTerminal(1, 0n, 0n, new Uint8Array(), 0)).toThrow(
		/^E_SINK_INTERNAL: /,
	);
	expect(() => writer.pushTerminal(4, 0n, 0n, new Uint8Array(33), 0)).toThrow(
		/^E_SINK_INTERNAL: /,
	);
	expect(writer.state()).toBe(0);
	expect(word(64)).toBe(0);
});
test("backpressure preserves the terminal reserve and commits once", () => {
	const { writer, fill, push, wide, word, view } = fixture();
	fill();
	expect(push(1)).toBe("wouldblock");
	expect([wide(72), wide(80)]).toEqual([0n, 0n]);
	const timestamp = (1n << 45n) + 12n;
	const offset = (1n << 37n) + 768n;
	const resetPayload = Uint8Array.from({ length: 32 }, (_, i) => i + 1);
	expect(writer.pushTerminal(5, timestamp, offset, resetPayload, 91)).toBe(
		true,
	);
	expect(writer.pushTerminal(3, 13n, 768n, new Uint8Array(), 0)).toBe(false);
	expect(writer.state()).toBe(1);
	expect(word(64)).toBe(960);
	const pos = 192 + 896;
	expect([
		word(pos),
		view.getUint8(pos + 4),
		word(pos + 24),
		word(pos + 28),
	]).toEqual([64, 5, 32, 91]);
	expect([wide(pos + 8), wide(pos + 16)]).toEqual([timestamp, offset]);
	expect([...new Uint8Array(view.buffer, pos + 32, 32)]).toEqual([
		...resetPayload,
	]);
	writer.setExited();
	expect(writer.state()).toBe(2);
});
for (const terminal of [false, true])
	test(`drop gap precedes ${terminal ? "terminal" : "resumed data"} and starts at first loss`, () => {
		const { writer, fill, push, wide, word, view, consume } = fixture(true);
		fill();
		expect(push(7, 768n)).toBe("dropped");
		expect(push(5, 775n)).toBe("dropped");
		expect([wide(72), wide(80), word(64)]).toEqual([2n, 12n, 896]);
		if (terminal)
			expect(writer.pushTerminal(3, 0n, 780n, new Uint8Array(), 0)).toBe(true);
		else {
			consume(256);
			expect(push(8, 780n)).toBe("written");
		}
		const pos = 192 + 896;
		expect([
			word(pos),
			view.getUint8(pos + 4),
			wide(pos + 16),
			word(pos + 24),
			word(pos + 28),
		]).toEqual([32, 7, 768n, 0, 2]);
		expect(view.getUint8(pos + 36)).toBe(terminal ? 3 : 1);
		expect(wide(pos + 48)).toBe(780n);
		expect(word(64)).toBe(terminal ? 960 : 968);
	});
test("pad a short remainder or emit WRAP before a larger record", () => {
	for (const size of [80, 128]) {
		const { push, fill, consume, word, view } = fixture();
		fill();
		consume(512);
		expect(push(size)).toBe("written");
		expect(word(192 + 896)).toBe(128);
		expect(view.getUint8(192 + 896 + 4)).toBe(size === 80 ? 1 : 6);
		expect(word(64)).toBe(size === 80 ? 1024 : 1184);
		const pos = size === 80 ? 192 + 896 : 192;
		expect(word(pos + 24)).toBe(size);
		expect([...new Uint8Array(view.buffer, pos + 32, size)]).toEqual(
			Array(size).fill(42),
		);
	}
});
