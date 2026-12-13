import { expect, test } from "bun:test";
import { Readable } from "node:stream";
import { decodeMirrorAdmission } from "../../src/native/datagrams/datagram-mirror-paced.js";
import {
	datagramReflectorRuleChecked,
	validateDatagramReflectorRule,
} from "../../src/native/datagrams/datagram-reflector.js";
import {
	runDiscardOp,
	runProbeOp,
} from "../../src/native/session/session-common.js";
import {
	finishNodeWriter,
	openNodeReadSink,
	readNativeIntoNode,
	writeNodeChunk,
} from "../../src/native/streams/stream-io.js";
import { isSocketAddress } from "../../src/wasm/client/connect-target.js";
import { releaseSocketStream } from "../../src/wasm/transport/direct-sockets-socket.js";

test("discard distinguishes unsupported, closed, timeout parameter and unexpected failure", async () => {
	const calls: (number | undefined)[] = [];
	const discard = async (timeout?: number) => {
		calls.push(timeout);
		return 5;
	};
	expect(await runDiscardOp(false, undefined)).toBeUndefined();
	expect(await runDiscardOp(true, discard)).toBeNull();
	expect(await runDiscardOp(false, discard, 19)).toBe(5);
	expect(calls).toEqual([19]);
	expect(await runProbeOp(true, async () => 7, 3)).toBe(3);
	expect(await runProbeOp(false, undefined, 3)).toBe(3);
	expect(await runProbeOp(false, async () => 0, 3)).toBe(0);
	for (const code of ["E_SESSION_CLOSED", "E_SESSION_IDLE_TIMEOUT"]) {
		const end = async () => {
			throw new Error(code);
		};
		expect(await runDiscardOp(false, end)).toBeNull();
		expect(await runProbeOp(false, end, 3)).toBe(3);
	}
	const fail = async () => {
		throw Error("E_INTERNAL: probe failure");
	};
	await expect(runDiscardOp(false, fail)).rejects.toMatchObject({
		code: "E_INTERNAL",
	});
	await expect(runProbeOp(false, fail, 0)).rejects.toMatchObject({
		code: "E_INTERNAL",
	});
});

test("paced admission preserves refused positions even with duplicate targets", () => {
	const result = decodeMirrorAdmission(["a", "b", "a"], {
		paced: true,
		admitted: 1,
		refused: Uint32Array.of(1, 2),
		codes: Uint8Array.of(2, 3),
	});
	expect(result.admitted).toBe(1);
	expect(
		result.refused.map(({ index, target, error }) => [
			index,
			target,
			error.code,
		]),
	).toEqual([
		[1, "b", "E_QUEUE_FULL"],
		[2, "a", "E_QUEUE_FULL"],
	]);
});

test("reflector validation distinguishes invalid shapes, bounds and native refusal", () => {
	const rule = {
		minLength: 4,
		replyLength: 4,
		match: [{ offset: 0, bytes: Uint8Array.of(1) }],
		rewrite: [],
	};
	const check = (patch: object) =>
		validateDatagramReflectorRule({ ...rule, ...patch });
	for (const patch of [
		{ minLength: 1.5 },
		{ replyLength: -1 },
		{ match: [{ offset: -1, bytes: Uint8Array.of(1) }] },
		{ rewrite: [{ op: "set", at: 0, value: 1.5 }] },
	])
		expect(() => check(patch)).toThrow(TypeError);
	expect(() => validateDatagramReflectorRule(null as never)).toThrow(TypeError);
	for (const patch of [
		{ replyLength: 0 },
		{ replyLength: 5 },
		{ minLength: 1201 },
		{ match: [{ offset: 0, bytes: new Uint8Array() }] },
		{ rewrite: [{ op: "set", at: 4, value: 0 }] },
		{ rewrite: [{ op: "set", at: 0, value: 256 }] },
	])
		expect(() => check(patch)).toThrow(RangeError);
	for (const kind of [RangeError, TypeError]) {
		expect(() =>
			datagramReflectorRuleChecked(() => {
				throw Error("Error: " + kind.name + ": rejected");
			}, rule),
		).toThrow(kind);
	}
});

test("stream terminal state takes precedence over a stale handle", async () => {
	const prior = new Error("prior");
	for (const sessionEnded of [true, false]) {
		const events: unknown[] = [];
		const state = { sessionEnded, sendError: prior, handle: null };
		const cb = (err?: Error | null) => events.push(err);
		writeNodeChunk(state, Buffer.of(1), cb, cb);
		finishNodeWriter(state, cb, cb);
		expect(events).toHaveLength(2);
		if (sessionEnded)
			for (const e of events)
				expect(e).toMatchObject({ code: "E_SESSION_CLOSED" });
		else {
			expect(events[0]).toBe(prior);
			expect(events[1]).toBeUndefined();
		}
		const stream = new Readable({ read() {} });
		const errors: unknown[] = [];
		const pushed: unknown[] = [];
		stream.push = (chunk) => {
			pushed.push(chunk);
			return false;
		};
		stream.destroy = ((e?: Error) => {
			errors.push(e);
			return stream;
		}) as typeof stream.destroy;
		expect(
			await readNativeIntoNode(stream, null, {
				sessionEnded: () => sessionEnded,
				destroyed: () => false,
				endWithSession() {
					throw Error("unexpected transition");
				},
			}),
		).toBe("done");
		if (sessionEnded)
			expect(errors).toEqual([
				expect.objectContaining({ code: "E_SESSION_CLOSED" }),
			]);
		else expect(errors).toEqual([]);
		expect(pushed).toEqual(sessionEnded ? [] : [null]);
		expect(() => openNodeReadSink(stream, null, false, false)).toThrow(
			/E_STREAM_RESET/,
		);
		expect(() => openNodeReadSink(stream, {}, false, true)).toThrow(
			/E_SINK_READ_ACTIVE/,
		);
	}
});

test("read group diagnostic windows keep native and dispatched counts separate", () => {
	const api =
		require("../../src/native/recv/read-group-diag.ts?isolated-window") as typeof import("../../src/native/recv/read-group-diag.js");
	let fed = 12,
		batched = 9;
	api.setActivePumpProvider(() => ({
		nativeDataEntries: () => fed,
		nativeBatchedEntries: () => batched,
	}));
	api.resetReadGroupDiagnostics();
	expect(api.readGroupAsStreamBatchDiagnostics()).toMatchObject({
		meanBytesPerCrossing: 0,
		batchedCrossings: 0,
	});
	fed += 4;
	batched += 4;
	Object.assign(api.diag, {
		dataEntries: 3,
		terminalEntries: 1,
		bytes: 12,
		maxEntryBytes: 7,
	});
	expect(api.readGroupAsStreamBatchDiagnostics()).toMatchObject({
		dataCrossings: 3,
		terminalCrossings: 1,
		bytes: 12,
		maxBatchBytes: 7,
		meanBytesPerCrossing: 4,
		batchedCrossings: 3,
	});
	fed++;
	expect(api.readGroupAsStreamBatchDiagnostics().batchedCrossings).toBe(4);
});

test("socket address syntax and port limits", () => {
	for (const value of [
		"[::1]:443",
		"[2001:db8::1]:65535",
		"[::ffff:127.0.0.1]:0",
		"127.0.0.1:0",
	])
		expect(isSocketAddress(value)).toBe(true);
	for (const value of [
		"[:::]:42",
		"[123]:1",
		"[invalid]:42",
		"[::1]:65536",
		"::1:443",
		"256.0.0.1:0",
		"01.2.3.4:10",
	])
		expect(isSocketAddress(value)).toBe(false);
});
test("socket cleanup attempts unlock even after synchronous cancellation failure", () => {
	const order: string[] = [];
	releaseSocketStream(
		() => {
			order.push("end");
			throw Error("already closed");
		},
		() => {
			order.push("unlock");
			throw Error("released");
		},
	);
	expect(order).toEqual(["end", "unlock"]);
});
