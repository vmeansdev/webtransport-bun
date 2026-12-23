import { expect, test } from "bun:test";
import {
	type DecodedWasmEvent,
	decodeWasmEvent,
} from "../../src/wasm/endpoint/event-decode.js";
import { dispatchDecodedWasmEvent } from "../../src/wasm/endpoint/event-dispatch.js";

// Internal v4 wire examples also used by crates/wasm/src/event_tests.rs.
// Final token and detail fields may be absent from older producers.
const examples: [number[], number, DecodedWasmEvent][] = [
	[[1, 1], 2, { type: "connected", conn: 1 }],
	[[2, 2, 4], 3, { type: "session-established", conn: 2, sessionId: 4n }],
	[
		[3, 3, 8, 2, 104, 105, 9],
		6,
		{
			type: "datagram",
			conn: 3,
			sessionId: 8n,
			payload: Uint8Array.of(104, 105),
			hostToken: 9,
		},
	],
	[[4, 4, 42, 0], 3, { type: "closed", conn: 4, code: 42, detail: "" }],
	[
		[5, 5, 12, 7, 1],
		5,
		{ type: "stream-opened", conn: 5, sessionId: 12n, stream: 7, bidi: true },
	],
	[
		[5, 5, 12, 7, 0],
		5,
		{ type: "stream-opened", conn: 5, sessionId: 12n, stream: 7, bidi: false },
	],
	[
		[6, 6, 1, 1, 1, 120, 3],
		6,
		{
			type: "stream-data",
			conn: 6,
			stream: 1,
			fin: true,
			payload: Uint8Array.of(120),
			hostToken: 3,
		},
	],
	[
		[6, 6, 1, 0, 1, 120, 0],
		6,
		{
			type: "stream-data",
			conn: 6,
			stream: 1,
			fin: false,
			payload: Uint8Array.of(120),
			hostToken: undefined,
		},
	],
	[[7, 7, 2, 1], 4, { type: "stream-reset", conn: 7, stream: 2, code: 1 }],
	[[8, 8, 3, 2], 4, { type: "stream-stopped", conn: 8, stream: 3, code: 2 }],
	[[11, 8, 3], 3, { type: "stream-finished", conn: 8, stream: 3 }],
	[
		[9, 9, 16, 0, 0, 0],
		5,
		{
			type: "session-closed",
			conn: 9,
			sessionId: 16n,
			code: 0,
			reason: "",
			detail: "",
		},
	],
	[
		[9, 9, 16, 42, 3, 98, 121, 101, 0],
		8,
		{
			type: "session-closed",
			conn: 9,
			sessionId: 16n,
			code: 42,
			reason: "bye",
			detail: "",
		},
	],
	[[10, 10, 4], 3, { type: "session-draining", conn: 10, sessionId: 4n }],
];
for (const [bytes, required, event] of examples)
	test(`v4 event bytes ${bytes.join(" ")}`, () => {
		const wire = Uint8Array.from(bytes);
		expect(decodeWasmEvent(wire)).toEqual(event);
		for (let i = 0; i < required; i++)
			expect(decodeWasmEvent(wire.subarray(0, i))).toBeNull();
		if (required < wire.length)
			expect(decodeWasmEvent(wire.subarray(0, required))).toEqual(
				"hostToken" in event ? { ...event, hostToken: undefined } : event,
			);
	});

test("close detail respects UTF-8 byte lengths and tolerates a truncated optional suffix", () => {
	const prefix = [4, 1, 42];
	for (const [suffix, detail] of [
		[[2, 0xc3, 0xa9], "é"],
		[[0x40], ""],
		[[2, 65], ""],
	] as const) {
		expect(decodeWasmEvent(Uint8Array.from([...prefix, ...suffix]))).toEqual({
			type: "closed",
			conn: 1,
			code: 42,
			detail,
		});
	}
});

test("stream data without a consumer returns its nonzero reservation synchronously", () => {
	const returned: number[] = [];
	for (const hostToken of [3, 0]) {
		dispatchDecodedWasmEvent(
			{
				type: "stream-data",
				conn: 6,
				stream: 1,
				fin: true,
				payload: Uint8Array.of(120),
				hostToken,
			},
			{},
			(token) => {
				returned.push(token);
				return true;
			},
		);
		expect(returned).toEqual([3]);
	}
});
