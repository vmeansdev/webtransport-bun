import { expect, test } from "bun:test";
import { Writable } from "node:stream";
import { nodeWritableToWebWritable } from "../../src/native/facade/web-streams-node-writable.js";
import { exposeSendStream } from "../../src/shared/facade-streams.js";
import { SendScheduler } from "../../src/shared/send-scheduler.js";
import type { WasmStream } from "../../src/wasm/api.js";
import { streamWritable } from "../../src/wasm/facade/wt-writable.js";
import {
	type ByobReader,
	WAIT_MS,
	withRig,
} from "../helpers/engine-parity-rig.js";
import { nativeFailure } from "../helpers/native-failure.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

test("changing sendOrder reprioritizes pending dispatch and preserves FIFO ties", async () => {
	const scheduler = new SendScheduler();
	const policy = { groupId: 1, sendOrder: 0 };
	const stream = exposeSendStream(
		new WritableStream(),
		policy,
		{ bytesWritten: 0 },
		scheduler,
	);
	const order: string[] = [];
	const queue = (name: string, p: typeof policy) =>
		scheduler.enqueue(p, async () => {
			order.push(name);
		});
	const done = Promise.all([
		queue("medium", { groupId: 1, sendOrder: 3 }),
		queue("raised", policy),
		queue("same", { groupId: 1, sendOrder: 7 }),
	]);
	stream.sendOrder = 7.8;
	await withTimeout(done, WAIT_MS, "drain");
	expect(order).toEqual(["raised", "same", "medium"]);
	expect(stream.sendOrder).toBe(7);
	expect(() => {
		stream.sendOrder = 1n as unknown as number;
	}).toThrow(TypeError);
	expect(stream.sendOrder).toBe(7);
	stream.sendOrder = 2 ** 63;
	expect(stream.sendOrder).toBe(-(2 ** 63));
	stream.sendOrder = Infinity;
	expect(stream.sendOrder).toBe(0);
});

for (const engine of ["native", "wasm"] as const) {
	const run = test.skipIf(engine === "wasm" && !wasmAvailable);
	run(
		`${engine} local streams have independent priorities and successful byte counts`,
		async () => {
			await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const peer = await rig.session();
				const uni = await client.createUnidirectionalStream({ sendOrder: 3 });
				const bidi = await client.createBidirectionalStream();
				expect(uni.sendOrder).toBe(3);
				expect(bidi.writable.sendOrder).toBe(0);
				const writer = uni.getWriter();
				uni.sendOrder = -7.8;
				expect(uni.sendOrder).toBe(-7);
				expect(bidi.writable.sendOrder).toBe(0);
				const initial = await uni.getStats();
				await writer.write(Uint8Array.of(0, 1, 2, 3).subarray(1));
				await writer.close();
				expect(initial).toEqual({ bytesWritten: 0 });
				expect(await uni.getStats()).toEqual({ bytesWritten: 3 });
				await expect(writer.write(Uint8Array.of(1))).rejects.toBeInstanceOf(
					TypeError,
				);
				expect(await uni.getStats()).toEqual({ bytesWritten: 3 });
				const w = bidi.writable.getWriter();
				await w.write(Uint8Array.of(7, 8));
				expect(await bidi.writable.getStats()).toEqual({ bytesWritten: 2 });
				const incoming = await readWithTimeout(
					peer.incomingBidirectionalStreams.getReader(),
					WAIT_MS,
					"peer accepts",
				);
				if (incoming.done) throw new Error("no bidi");
				const reply = incoming.value.writable.getWriter();
				await reply.write(Uint8Array.of(1, 2, 3, 4));
				await reply.close();
				expect(await bidi.readable.getStats()).toEqual({ bytesRead: 0 });
				const reader = bidi.readable.getReader();
				const chunk = await readWithTimeout(reader, WAIT_MS, "reply");
				expect(chunk.value).toEqual(Uint8Array.of(1, 2, 3, 4));
				expect(await bidi.readable.getStats()).toEqual({ bytesRead: 4 });
				expect((await readWithTimeout(reader, WAIT_MS, "FIN")).done).toBe(true);
				expect(await bidi.readable.getStats()).toEqual({ bytesRead: 4 });
			});
		},
		15000,
	);
	run(
		`${engine} peer streams count only BYOB delivery through FIN`,
		async () => {
			await withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const peer = await rig.session();
				const bidi = await peer.createBidirectionalStream();
				const sender = bidi.writable.getWriter();
				await sender.write(Uint8Array.of(1, 2, 3, 4, 5, 6));
				await sender.close();
				const incoming = await readWithTimeout(
					client.incomingBidirectionalStreams.getReader(),
					WAIT_MS,
					"incoming",
				);
				if (incoming.done) throw new Error("missing peer bidi");
				const { writable, readable } = incoming.value;
				expect(writable.sendOrder).toBe(0);
				writable.sendOrder = 13;
				expect(writable.sendOrder).toBe(13);
				const local = await client.createUnidirectionalStream({ sendOrder: 1 });
				const dispatch: number[] = [];
				const schedulers = new Set<SendScheduler>();
				const enqueue = SendScheduler.prototype.enqueue;
				try {
					SendScheduler.prototype.enqueue = function (policy, run) {
						schedulers.add(this);
						return enqueue.call(this, policy, () => {
							dispatch.push(policy.sendOrder);
							return run();
						});
					};
					await withTimeout(
						Promise.all([
							local.getWriter().write(Uint8Array.of(10)),
							writable.getWriter().write(Uint8Array.of(11)),
						]),
						WAIT_MS,
						"peer and local dispatch",
					);
				} finally {
					SendScheduler.prototype.enqueue = enqueue;
				}
				expect(schedulers.size).toBe(1);
				expect(dispatch).toEqual([13, 1]);
				expect(await writable.getStats()).toEqual({ bytesWritten: 1 });
				const reader = (
					readable as unknown as { getReader(o: { mode: "byob" }): ByobReader }
				).getReader({ mode: "byob" });
				for (let i = 1; i <= 3; i++) {
					const read = await readWithTimeout(
						reader as unknown as Parameters<
							typeof readWithTimeout<Uint8Array, [Uint8Array]>
						>[0],
						WAIT_MS,
						"BYOB",
						new Uint8Array(2),
					);
					expect(read.value).toEqual(Uint8Array.of(2 * i - 1, 2 * i));
					expect(await readable.getStats()).toEqual({ bytesRead: 2 * i });
				}
				expect(
					(
						await readWithTimeout(
							reader as unknown as Parameters<
								typeof readWithTimeout<Uint8Array, [Uint8Array]>
							>[0],
							WAIT_MS,
							"FIN",
							new Uint8Array(1),
						)
					).done,
				).toBe(true);
				expect(await readable.getStats()).toEqual({ bytesRead: 6 });
				const other = await peer.createUnidirectionalStream();
				await other.getWriter().write(Uint8Array.of(9));
				const uni = await readWithTimeout(
					client.incomingUnidirectionalStreams.getReader(),
					WAIT_MS,
					"peer uni",
				);
				if (uni.done) throw new Error("missing peer uni");
				expect(await uni.value.getStats()).toEqual({ bytesRead: 0 });
				await uni.value.cancel();
				expect(await uni.value.getStats()).toEqual({ bytesRead: 0 });
			});
		},
		15000,
	);
}

test("failed underlying writes never increment bytesWritten", async () => {
	const failure = nativeFailure("E_STREAM_RESET: refused write");
	for (const kind of ["native", "wasm"]) {
		const calls: number[] = [];
		const stream =
			kind === "native"
				? nodeWritableToWebWritable(
						new Writable({
							write(chunk, _encoding, callback) {
								calls.push(chunk.byteLength);
								callback(calls.length === 1 ? undefined : failure);
							},
						}),
					)
				: streamWritable(
						{
							async writeAll(bytes: Uint8Array) {
								calls.push(bytes.byteLength);
								if (calls.length > 1) throw failure;
							},
						} as unknown as WasmStream,
						false,
					);
		const writer = stream.getWriter();
		await withTimeout(writer.write(Uint8Array.of(7)), WAIT_MS, "seed write");
		expect(await stream.getStats()).toEqual({ bytesWritten: 1 });
		const error = await withTimeout(
			writer.write(Uint8Array.of(1, 2)).then(
				() => {
					throw Error("write succeeded");
				},
				(reason: unknown) => reason,
			),
			WAIT_MS,
			"write rejection",
		);
		if (kind === "native")
			expect(error).toMatchObject({
				code: "E_STREAM_RESET",
				message: failure.message,
			});
		else expect(error).toBe(failure);
		expect(calls).toEqual([1, 2]);
		expect(await stream.getStats(), "only accepted writes count").toEqual({
			bytesWritten: 1,
		});
	}
});

test("in-flight dispatch stays pending exactly once while later work changes priority", async () => {
	for (const engine of ["wasm", "native"]) {
		const scheduler = new SendScheduler();
		const policy = { groupId: 1, sendOrder: 0 };
		const starts: string[] = [];
		let release!: () => void;
		const gate = new Promise<void>((resolve) => {
			release = resolve;
		});
		let entered!: () => void;
		const started = new Promise<void>((resolve) => {
			entered = resolve;
		});
		const writeAll = async (bytes: Uint8Array) => {
			starts.push(`write ${bytes[0]}`);
			entered();
			await gate;
		};
		const stream =
			engine === "wasm"
				? streamWritable(
						{ writeAll } as unknown as WasmStream,
						false,
						scheduler,
						policy,
					)
				: nodeWritableToWebWritable(
						new Writable({
							write(bytes, _encoding, callback) {
								void writeAll(bytes).then(() => callback(), callback);
							},
						}),
						scheduler,
						policy,
					);
		let finished = false;
		const writer = stream.getWriter();
		const first = writer.write(Uint8Array.of(1)).then(() => {
			finished = true;
		});
		try {
			await withTimeout(started, 1000, "write started");
			const queue = (name: string, p: typeof policy) =>
				scheduler.enqueue(p, async () => {
					starts.push(name);
				});
			const pending = Promise.all([
				queue("medium", { groupId: 1, sendOrder: 3 }),
				queue("raised", policy),
			]);
			stream.sendOrder = 8;
			await withTimeout(pending, 1000, "later dispatch");
			expect(starts, "dispatch must start once").toEqual([
				"write 1",
				"raised",
				"medium",
			]);
			expect(finished).toBe(false);
			expect(await stream.getStats()).toEqual({ bytesWritten: 0 });
		} finally {
			release();
		}
		await withTimeout(first, 1000, "original write");
		await withTimeout(writer.write(Uint8Array.of(2)), 1000, "next write");
		expect(starts).toEqual(["write 1", "raised", "medium", "write 2"]);
		expect(await stream.getStats()).toEqual({ bytesWritten: 2 });
	}
});
