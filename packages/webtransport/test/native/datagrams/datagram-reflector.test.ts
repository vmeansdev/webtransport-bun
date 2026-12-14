import { describe, expect, it } from "bun:test";
import type { DatagramReflectorRule } from "../../../src/native/datagrams/datagram-reflector.js";
import {
	applyDatagramReflectorRule,
	datagramReflectorRuleChecked,
	mapReflectorError,
	REFLECTOR_MAX_OPS,
} from "../../../src/native/datagrams/datagram-reflector.js";

const G6_RULE: DatagramReflectorRule = {
	minLength: 48,
	replyLength: 48,
	match: [
		{ offset: 0, bytes: new Uint8Array([0x54, 0x4c]) },
		{ offset: 2, bytes: new Uint8Array([3, 0]) },
		{ offset: 44, bytes: new Uint8Array([1]) },
	],
	rewrite: [
		{ op: "copy", from: 12, to: 28, length: 8 },
		{ op: "zero", at: 4, length: 8 },
		{ op: "nowNs", at: 12 },
		{ op: "holdNs", at: 36 },
		{ op: "set", at: 44, value: 2 },
	],
};

function stamp(actual: bigint, sequence: bigint): Uint8Array {
	const bytes = new Uint8Array(64);
	const view = new DataView(bytes.buffer);
	view.setUint16(0, 0x4c54, true);
	view.setUint16(2, 3, true);
	view.setBigUint64(4, 7n, true);
	view.setBigUint64(12, actual, true);
	view.setBigUint64(20, sequence, true);
	bytes[44] = 1;
	return bytes;
}

describe("datagram reflector rule validation", () => {
	it("accepts the G6 rule and forwards a native-shaped object", () => {
		const seen: unknown[] = [];
		datagramReflectorRuleChecked((native) => seen.push(native), G6_RULE);
		expect(seen).toHaveLength(1);
		expect(seen[0]).toMatchObject({
			minLength: 48,
			replyLength: 48,
			matches: [
				{ offset: 0, bytes: [0x54, 0x4c] },
				{ offset: 2, bytes: [3, 0] },
				{ offset: 44, bytes: [1] },
			],
			rewrite: [
				{ op: "copy", from: 12, to: 28, length: 8 },
				{ op: "zero", at: 4, length: 8 },
				{ op: "nowNs", at: 12 },
				{ op: "holdNs", at: 36 },
				{ op: "set", at: 44, value: 2 },
			],
		});
		datagramReflectorRuleChecked((native) => seen.push(native), null);
		expect(seen).toHaveLength(2);
		expect(seen[1]).toBeNull();
	});

	it("throws TypeError for shape errors before calling native", () => {
		const install = () => {
			throw new Error("must not be called");
		};
		expect(() => datagramReflectorRuleChecked(install, {} as never)).toThrow(
			TypeError,
		);
		expect(() =>
			datagramReflectorRuleChecked(install, { ...G6_RULE, match: [] }),
		).toThrow(TypeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				rewrite: [{ op: "xor", at: 0 } as never],
			}),
		).toThrow(TypeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				rewrite: Array.from(
					{ length: 17 },
					() => ({ op: "set", at: 0, value: 0 }) as const,
				),
			}),
		).toThrow(TypeError);
	});

	it("accepts exactly eight matches and sixteen operations", () => {
		expect(REFLECTOR_MAX_OPS).toBe(16);
		const match = Array.from({ length: 8 }, (_, offset) => ({
			offset,
			bytes: Uint8Array.of(0),
		}));
		const rewrite = Array.from({ length: 16 }, (_, at) => ({
			op: "set" as const,
			at,
			value: at,
		}));
		const seen: unknown[] = [];
		datagramReflectorRuleChecked((native) => seen.push(native), {
			...G6_RULE,
			match,
			rewrite,
		});
		expect(seen).toHaveLength(1);
		expect(() =>
			datagramReflectorRuleChecked((native) => seen.push(native), {
				...G6_RULE,
				match: [...match, { offset: 8, bytes: Uint8Array.of(1) }],
				rewrite,
			}),
		).toThrow(TypeError);
		expect(seen).toHaveLength(1);
	});

	it("throws TypeError for a non-Uint8Array match.bytes typed array", () => {
		const install = () => {
			throw new Error("must not be called");
		};
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				match: [{ offset: 0, bytes: new Int16Array([300]) as never }],
			}),
		).toThrow(TypeError);
	});

	it("accepts a Uint8Array match.bytes pattern of length 8 at offset 0", () => {
		const seen: unknown[] = [];
		datagramReflectorRuleChecked((native) => seen.push(native), {
			...G6_RULE,
			match: [{ offset: 0, bytes: new Uint8Array(8) }],
		});
		expect(seen).toHaveLength(1);
	});

	it("throws RangeError for bound errors before calling native", () => {
		const install = () => {
			throw new Error("must not be called");
		};
		expect(() =>
			datagramReflectorRuleChecked(install, { ...G6_RULE, replyLength: 49 }),
		).toThrow(RangeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				rewrite: [{ op: "nowNs", at: 41 }],
			}),
		).toThrow(RangeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				match: [{ offset: 47, bytes: new Uint8Array([1, 2]) }],
			}),
		).toThrow(RangeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				rewrite: [{ op: "set", at: 0, value: 256 }],
			}),
		).toThrow(RangeError);
		expect(() =>
			datagramReflectorRuleChecked(install, {
				...G6_RULE,
				minLength: 1201,
				replyLength: 1201,
			}),
		).toThrow(RangeError);
	});
});

describe("reference reflector semantics", () => {
	it("reproduces writeReflection for the G6 rule", () => {
		const reply = applyDatagramReflectorRule(
			stamp(123n, 9n),
			G6_RULE,
			500n,
			40n,
		);
		expect(reply).not.toBeNull();
		if (!reply) throw new Error("expected reflected datagram");
		const view = new DataView(reply.buffer, reply.byteOffset);
		expect(reply.byteLength).toBe(48);
		expect(view.getUint16(0, true)).toBe(0x4c54);
		expect(view.getUint16(2, true)).toBe(3);
		expect(view.getBigUint64(4, true)).toBe(0n);
		expect(view.getBigUint64(12, true)).toBe(500n);
		expect(view.getBigUint64(20, true)).toBe(9n);
		expect(view.getBigUint64(28, true)).toBe(123n);
		expect(view.getBigUint64(36, true)).toBe(40n);
		expect(reply[44]).toBe(2);
	});

	for (const kind of ["offset Buffer", "Uint8Array"]) {
		it(`${kind} reflection copies the reply prefix independently of the input`, () => {
			const backing =
				kind === "offset Buffer" ? Buffer.alloc(68, 0xff) : new Uint8Array(64);
			const packet =
				kind === "offset Buffer" ? backing.subarray(2, 66) : backing;
			packet.set(stamp(123n, 9n));
			const original = Array.from(backing);
			const reply = applyDatagramReflectorRule(packet, G6_RULE, 500n, 40n);
			if (!reply) throw new Error("expected reflected datagram");
			expect(reply.byteLength).toBe(48);
			expect(reply[44]).toBe(2);
			expect(Array.from(backing)).toEqual(original);
			packet[1] = 0;
			expect(reply[1]).toBe(0x4c);
			reply[0] = 0;
			expect(packet[0]).toBe(0x54);
		});
	}

	it("returns null for a non-matching datagram", () => {
		const other = stamp(1n, 2n);
		for (const offset of [0, 1, 2, 3, 44]) {
			const changed = other.slice();
			changed[offset] = 255;
			expect(applyDatagramReflectorRule(changed, G6_RULE, 0n, 0n)).toBeNull();
		}
		expect(
			applyDatagramReflectorRule(
				stamp(1n, 2n).subarray(0, 47),
				G6_RULE,
				0n,
				0n,
			),
		).toBeNull();
	});
});

describe("mapReflectorError", () => {
	it("maps a bare prefix and a napi-style prefix", () => {
		const bare = mapReflectorError(new Error("RangeError: at exceeds 48"));
		expect(bare).toBeInstanceOf(RangeError);
		expect((bare as RangeError).message).toBe("at exceeds 48");
		const napi = mapReflectorError(new Error("Failed: TypeError: unknown op"));
		expect(napi).toBeInstanceOf(TypeError);
		expect((napi as TypeError).message).toBe("unknown op");
	});

	it("leaves a message that merely contains a prefix mid-text unchanged", () => {
		const original = new Error("the peer reported RangeError: at exceeds 48");
		expect(mapReflectorError(original)).toBe(original);
	});
});
