/**
 * G11-T fixes B and A: the direct byte-stream readable every native-backed
 * incoming stream uses (native-readable.ts), and the default-on cross-stream
 * read group that feeds many of them through one crossing (read-group.ts,
 * crates/core/src/read_group.rs).
 *
 * The readable and the pump are driven against fake handles and a fake group
 * so the lifecycle assertions do not depend on network timing; the real
 * transfers then run each delivery shape in its own process (the knobs are
 * resolved once per process).
 */

import { describe, expect, it } from "bun:test";
import { __TESTING__ } from "../../../src/internal.js";
import { readWithTimeout } from "../../helpers/harness.js";
import {
	ownerFor,
	READ_MS,
	scriptedHandle,
	tick,
	within,
} from "../../helpers/native-readable-setup.js";
import { nativeFailure } from "../../helpers/native-failure.js";

describe("direct native readable (fix B)", () => {
	it("delivers each crossing as one chunk, in order, then closes on EOF", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const first = readWithTimeout(reader, READ_MS, "first");
		await tick();
		h.settle(new Uint8Array([1, 2, 3]));
		expect(Array.from((await first).value ?? [])).toEqual([1, 2, 3]);
		const second = readWithTimeout(reader, READ_MS, "second");
		await tick();
		h.settle(new Uint8Array([4]));
		expect(Array.from((await second).value ?? [])).toEqual([4]);
		const last = readWithTimeout(reader, READ_MS, "last");
		await tick();
		h.settle(null);
		expect((await last).done).toBe(true);
		expect(o.events).toEqual(["bytes:3", "bytes:1", "end"]);
		expect(h.reads).toBe(3);
	});

	it("reads the addon while a reader waits and at most one chunk ahead (backpressure)", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		await tick();
		await tick();
		// highWaterMark 0: no read is issued before anyone asks.
		expect(h.reads).toBe(0);
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		expect(h.inFlight).toBe(1);
		h.settle(new Uint8Array(8));
		await pending;
		await tick();
		// Another read may wait without a pull to say so (Bun pulls once for
		// several waiting reads): the readable reads once more.
		expect(h.reads).toBe(2);
		expect(h.inFlight).toBe(1);
		// Nobody waited for that chunk: it stays queued and nothing further is
		// read, however long the reader stalls.
		h.settle(Uint8Array.of(11, 12, 13, 14));
		await tick();
		await tick();
		expect(h.reads).toBe(2);
		expect(h.inFlight).toBe(0);
		// The queued chunk answers the next read without crossing the addon.
		expect((await readWithTimeout(reader, READ_MS, "queued")).value).toEqual(
			Uint8Array.of(11, 12, 13, 14),
		);
		await tick();
		expect(h.reads).toBe(2);
		reader.releaseLock();
	});

	it("serves every one of several concurrent reads, default and BYOB", async () => {
		for (const mode of ["default", "byob"] as const) {
			const h = scriptedHandle();
			const o = ownerFor(h.handle);
			const readable = __TESTING__.createNativeByteReadableForTests(o.owner);
			const read =
				mode === "byob"
					? (() => {
							const r = (
								readable as unknown as {
									getReader(o: { mode: "byob" }): {
										read(
											v: Uint8Array,
										): Promise<{ done: boolean; value?: Uint8Array }>;
										releaseLock(): void;
									};
								}
							).getReader({ mode: "byob" });
							return () =>
								readWithTimeout(
									r as unknown as Parameters<
										typeof readWithTimeout<Uint8Array, [Uint8Array]>
									>[0],
									READ_MS,
									`${mode} read`,
									new Uint8Array(4),
								);
						})()
					: (() => {
							const r = readable.getReader();
							return () => readWithTimeout(r, READ_MS, `${mode} read`);
						})();
			const reads = Array.from({ length: 5 }, () => read());
			const got: number[][] = [];
			for (let i = 0; i < reads.length; i++) {
				await tick();
				h.settle(Uint8Array.of(i + 1));
				got.push(Array.from((await reads[i])?.value ?? []));
			}
			expect(got).toEqual([[1], [2], [3], [4], [5]]);
		}
	});

	it("re-reads past an empty crossing instead of stalling the reader", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		h.settle(new Uint8Array(0));
		await tick();
		expect(h.inFlight).toBe(1);
		h.settle(new Uint8Array([9]));
		expect(Array.from((await pending).value ?? [])).toEqual([9]);
	});

	it("errors the stream with the owner's mapping for a failure it resolves with", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		h.settle(nativeFailure("E_STREAM_RESET"));
		await expect(pending).rejects.toThrow("mapped:E_STREAM_RESET");
		expect(o.events).toEqual(["error:E_STREAM_RESET"]);
	});

	it("errors the stream for a rejected read too", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		h.settle(new Error("boom"));
		await expect(pending).rejects.toThrow("mapped:boom");
		expect(o.events).toEqual(["error:boom"]);
	});

	it("settles a waiting read with a close when the owner releases mid-read", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		o.release();
		h.settle(new Uint8Array([1]));
		// What the next pull would have done: the reader is answered, with
		// no bytes from the released handle and no owner event.
		expect((await pending).done).toBe(true);
		expect(o.events).toEqual([]);
	});

	it("drops a read that completes after a cancel", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		const pending = readWithTimeout(reader, READ_MS, "pending");
		await tick();
		await within(reader.cancel("bye"), "reader.cancel('bye')");
		expect((await pending).done).toBe(true);
		h.settle(new Uint8Array([1]));
		await tick();
		await tick();
		expect(o.events).toEqual(["cancel:bye"]);
	});

	it("closes at once when the owner has no handle", async () => {
		const o = ownerFor({ read: async () => null });
		o.release();
		const reader = __TESTING__
			.createNativeByteReadableForTests(o.owner)
			.getReader();
		expect((await readWithTimeout(reader, READ_MS, "reader.read()")).done).toBe(
			true,
		);
	});

	it("passes cancel to the owner with its reason", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const readable = __TESTING__.createNativeByteReadableForTests(o.owner);
		await within(readable.cancel("bye"), "readable.cancel('bye')");
		expect(o.events).toEqual(["cancel:bye"]);
		expect(h.reads).toBe(0);
	});

	it("serves a BYOB reader, splitting a crossing across small views", async () => {
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const readable = __TESTING__.createNativeByteReadableForTests(o.owner);
		const reader = (
			readable as unknown as {
				getReader(o: { mode: "byob" }): {
					read(v: Uint8Array): Promise<{ value?: Uint8Array; done: boolean }>;
					cancel(reason?: unknown): Promise<void>;
					releaseLock(): void;
				};
			}
		).getReader({ mode: "byob" });
		const first = readWithTimeout(reader, READ_MS, "first", new Uint8Array(2));
		await tick();
		h.settle(new Uint8Array([1, 2, 3]));
		expect(Array.from((await first).value ?? [])).toEqual([1, 2]);
		const rest = await readWithTimeout(
			reader,
			READ_MS,
			"byob read rest",
			new Uint8Array(8),
		);
		expect(Array.from(rest.value ?? [])).toEqual([3]);
		expect(h.reads).toBe(1);
		// EOF must settle a BYOB read that is already waiting.
		const end = readWithTimeout(reader, READ_MS, "end", new Uint8Array(4));
		await tick();
		h.settle(null);
		expect((await end).done).toBe(true);
	});
});

describe("direct pull lifecycle on owner failure", () => {
	for (const phase of ["before pull", "during pull"]) {
		it("preserves the release cause " + phase, async () => {
			const h = scriptedHandle();
			const o = ownerFor(h.handle);
			const cause = Error("session closed");
			const pulls: string[] = [];
			o.owner.onPullStart = () => pulls.push("start");
			o.owner.onPullEnd = () => pulls.push("end");
			o.owner.releasedError = () => cause;
			if (phase === "before pull") o.release();
			const reader = __TESTING__
				.createNativeByteReadableForTests(o.owner)
				.getReader();
			const pending = readWithTimeout(reader, READ_MS, "release failure");
			if (phase === "during pull") {
				await tick();
				expect(h.reads).toBe(1);
				o.release();
				h.settle(Error("late native rejection"));
			}
			await expect(pending).rejects.toBe(cause);
			await tick();
			expect(pulls).toEqual(["start", "end"]);
			expect(o.events).toEqual([]);
		});
	}
	for (const phase of ["pull", "read ahead"]) {
		it("surfaces synchronous owner failures during " + phase, async () => {
			const h = scriptedHandle();
			const o = ownerFor(h.handle);
			const cause = Error("cannot begin read");
			let attempts = 0;
			let ends = 0;
			o.owner.onRead = () => {
				attempts++;
				if (attempts === (phase === "pull" ? 1 : 2)) throw cause;
			};
			o.owner.onPullEnd = () => {
				ends++;
			};
			const reader = __TESTING__
				.createNativeByteReadableForTests(o.owner)
				.getReader();
			const pending = readWithTimeout(reader, READ_MS, "owner failure");
			if (phase === "pull") await expect(pending).rejects.toBe(cause);
			else {
				await tick();
				h.settle(Uint8Array.of(9));
				expect((await pending).value).toEqual(Uint8Array.of(9));
				await expect(
					readWithTimeout(reader, READ_MS, "late failure"),
				).rejects.toBe(cause);
			}
			await tick();
			expect(ends).toBe(1);
			expect(h.reads).toBe(phase === "pull" ? 0 : 1);
		});
	}
});

it("settles an in-flight read when the handle disappears without an eager release notification", async () => {
	const h = scriptedHandle();
	const o = ownerFor(h.handle);
	const reader = __TESTING__
		.createNativeByteReadableForTests(o.owner)
		.getReader();
	const pending = readWithTimeout(reader, READ_MS, "missing owner");
	await tick();
	expect(h.inFlight).toBe(1);
	o.owner.current = () => null;
	h.settle(Uint8Array.of(7));
	expect(await pending).toMatchObject({ done: true });
	expect(o.events).toEqual([]);
});
