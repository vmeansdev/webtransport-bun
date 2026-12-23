import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { Readable } from "node:stream";
import { __TESTING__ } from "../../src/index.js";
import {
	buildNativeAddonLoadErrorMessage,
	requireNativeAddon,
} from "../../src/native/addon.js";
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
import { isPeerStreamReset } from "../../src/native/native-failure.js";
import { isSocketAddress } from "../../src/wasm/client/connect-target.js";
import { releaseSocketStream } from "../../src/wasm/transport/direct-sockets-socket.js";
import { withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";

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
		const nativeCalls: string[] = [];
		const state = {
			sessionEnded,
			sendError: prior,
			handle: sessionEnded
				? {
						id: 1,
						async write() {
							nativeCalls.push("write");
							return null;
						},
						async finish() {
							nativeCalls.push("finish");
							return null;
						},
					}
				: null,
		};
		const order: string[] = [];
		const hook = (err: Error) => {
			order.push("hook");
			events.push(err);
		};
		const cb = (err?: Error | null) => {
			order.push("callback");
			events.push(err);
		};
		writeNodeChunk(state, Buffer.of(1), cb, hook);
		finishNodeWriter(state, cb, hook);
		expect(nativeCalls).toEqual([]);
		if (sessionEnded) {
			expect(order).toEqual(["hook", "callback", "hook", "callback"]);
			expect(events[0]).toMatchObject({ code: "E_SESSION_CLOSED" });
			expect(events[1]).toBe(events[0]);
			expect(events[2]).toMatchObject({ code: "E_SESSION_CLOSED" });
			expect(events[3]).toBe(events[2]);
		} else {
			expect(order).toEqual(["callback", "callback"]);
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

test("a rejected native read preserves a reset unless the session ended in flight", async () => {
	for (const closing of [false, true]) {
		const stream = new Readable({ read() {} });
		const errors: unknown[] = [];
		stream.destroy = ((reason?: Error) => {
			errors.push(reason);
			return stream;
		}) as typeof stream.destroy;
		let ended = false;
		const read = readNativeIntoNode(
			stream,
			{
				async read() {
					throw nativeFailure("E_STREAM_RESET: reset");
				},
			},
			{
				sessionEnded: () => ended,
				destroyed: () => false,
				endWithSession() {
					throw Error("unexpected session transition");
				},
			},
		);
		ended = closing;
		expect(await read).toBe("done");
		expect(errors).toEqual([
			expect.objectContaining({
				code: closing ? "E_SESSION_CLOSED" : "E_STREAM_RESET",
			}),
		]);
		expect(stream.readableLength).toBe(0);
	}
});

test("an untouched reader opens a native sink and releases the exact shared buffer after exit", async () => {
	const events: string[] = [];
	const exit = Promise.withResolvers<boolean>();
	let buffer: ArrayBufferLike | undefined;
	const handle = {
		openReadSink(bytes: Uint8Array, opts: { dataCapacity: number }) {
			buffer = bytes.buffer;
			expect(opts.dataCapacity).toBe(65536);
			events.push("open");
			return {
				dataCapacity: 65536,
				flags: 0,
				monotonicAnchorUs: 12,
				wallAnchorUs: 23,
			};
		},
		sinkCloseBegin() {
			events.push("begin");
		},
		async sinkWaitExit() {
			events.push("waiting");
			const done = await withTimeout(exit.promise, 1000, "producer exit");
			events.push("exit");
			return done;
		},
		sinkReleaseBuffer() {
			events.push("release");
			return true;
		},
	};
	const stream = new Readable({ read() {} });
	const sink = openNodeReadSink(stream, handle, false, false, {
		ringBytes: 65536,
	});
	try {
		expect(sink.buffer).toBeInstanceOf(SharedArrayBuffer);
		expect(buffer).toBe(sink.buffer);
		expect(sink.descriptor).toMatchObject({
			dataCapacity: 65536,
			monotonicAnchorUs: 12,
			wallAnchorUs: 23,
		});
	} finally {
		const closing = sink.close();
		try {
			await Promise.resolve();
			expect(events, "wait for producer exit").toEqual([
				"open",
				"begin",
				"waiting",
			]);
		} finally {
			exit.resolve(true);
			try {
				await withTimeout(closing, 1500, "native sink close");
			} finally {
				stream.destroy();
			}
		}
	}
	expect(events).toEqual(["open", "begin", "waiting", "exit", "release"]);
});

test("strict unhandled stream errors surface asynchronously only without an application listener", () => {
	const file = new URL("../../src/native/streams/stream-io.ts", import.meta.url)
		.href;
	for (const handled of [false, true]) {
		const child = Bun.spawnSync(
			[
				process.execPath,
				"-e",
				`
 import {EventEmitter} from "node:events";
 import {reportUnhandledStreamErrors} from ${JSON.stringify(file)};
 const stream=new EventEmitter();
 const error=new Error("strict sentinel");
 process.once("uncaughtException",e=>{console.log(e===error?"original":"different");process.exitCode=42;});
 reportUnhandledStreamErrors(stream,"recv",true);
 if(${handled})stream.on("error",()=>console.log("handled"));
 stream.emit("error",error);
 console.log("returned");
 `,
			],
			{ timeout: 5000 },
		);
		expect(child.stdout.toString().trim().split(/\r?\n/)).toEqual(
			handled ? ["handled", "returned"] : ["returned", "original"],
		);
		expect(child.exitCode).toBe(handled ? 0 : 42);
	}
});

test("a peer reset is known by its fields, never by its text", () => {
	const text = "E_STREAM_RESET: stream reset by peer (code 17)";
	expect(isPeerStreamReset(nativeFailure(text, { streamErrorCode: 0 }))).toBe(
		true,
	);
	expect(isPeerStreamReset(nativeFailure(text))).toBe(false);
	expect(
		isPeerStreamReset(nativeFailure("E_STOP_SENDING", { streamErrorCode: 17 })),
	).toBe(false);
	expect(isPeerStreamReset(new Error(text))).toBe(false);
	expect(isPeerStreamReset(text)).toBe(false);
	expect(isPeerStreamReset(null)).toBe(false);
});
test("the built native addon provides separate closable read groups", () => {
	const first = __TESTING__.createNativeReadGroupForTests();
	try {
		const second = __TESTING__.createNativeReadGroupForTests();
		try {
			expect(first).not.toBeNull();
			expect(second).not.toBeNull();
			expect(first!.id).not.toBe(second!.id);
		} finally {
			second?.close();
		}
	} finally {
		first?.close();
	}
});

test("an empty addon search is distinct from a missing second copy", () => {
	expect(buildNativeAddonLoadErrorMessage([])).toContain("no load attempts");
	const request = resolve(import.meta.dir, "absent-copy.node");
	expect(() => requireNativeAddon(request)).toThrow(request);
});

test("the active addon's batch snapshots isolate overlapping input views", () => {
	const config = __TESTING__.datagramBatchConfigForTests();
	expect(Object.isFrozen(config)).toBe(true);
	expect(config.defaultBatchSize).toBe(64);
	expect(config.maxBatchSize).toBe(256);
	expect(config.diagnosticsEnabled).toBe(
		process.env.WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS === "1",
	);
	const mode = __TESTING__.nativePayloadDeliveryModeForTests();
	expect(mode).toBe(
		process.env.WEBTRANSPORT_PAYLOAD_DELIVERY === "buffer-copy"
			? "buffer-copy"
			: "arraybuffer",
	);
	expect(__TESTING__.nativePayloadEngineOwnedMaxBytesForTests()).toBe(262144);

	const source = Buffer.from([91, 1, 2, 3, 92]);
	const batch = __TESTING__.materializePayloadBatchForTests([
		source.subarray(1, 3),
		new Uint8Array(source.buffer, source.byteOffset + 2, 2),
	]);
	if (!batch || batch.length !== 2) throw new Error("expected two payloads");
	source.fill(0);
	expect(Array.from(batch[0]!)).toEqual([1, 2]);
	expect(Array.from(batch[1]!)).toEqual([2, 3]);
	batch[0]![1] = 77;
	expect(batch[1]![0]).toBe(2);
	expect(source[2]).toBe(0);
});
