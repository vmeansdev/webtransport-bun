import { describe, expect, it } from "bun:test";
import { __TESTING__ } from "../../../src/internal.js";
import { parseReadGroupEnabled } from "../../../src/native/recv/read-group.js";
import { readGroupKeyAvailable } from "../../../src/native/recv/read-group-diag.js";
import { childResult, runChild } from "../../helpers/child.js";
import { readWithTimeout } from "../../helpers/harness.js";
import {
	abandonedRead,
	fakeGroup,
	feedable,
	ownerFor,
	READ_MS,
	scriptedHandle,
	tick,
	within,
} from "../../helpers/native-readable-setup.js";

describe("read group pump (fix A)", () => {
	it("admits a key only after both sink and feeder release it", () => {
		const sinks = new Map([[7, {}]]);
		const feeding = new Set([7, 8]);
		expect(
			readGroupKeyAvailable(7, sinks, feeding),
			"both owners retain key 7",
		).toBe(false);
		expect(
			readGroupKeyAvailable(8, sinks, feeding),
			"feeder retains key 8",
		).toBe(false);
		feeding.delete(7);
		expect(readGroupKeyAvailable(7, sinks, feeding), "sink retains key 7").toBe(
			false,
		);
		sinks.delete(7);
		expect(
			readGroupKeyAvailable(7, sinks, feeding),
			"released key 7 is reusable",
		).toBe(true);
	});

	it("starts no feeder and reads nothing ahead until the first read", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const r = pump
			.attach(f.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		await tick();
		await tick();
		expect(f.feeds).toEqual([]);
		expect(g.parked).toBe(false);
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		expect(key, "first feeder key").toBe(1);
		expect(f.feeds, "forward effective stream batch budget").toEqual([
			[7, key, __TESTING__.streamBatchConfigForTests().batchBytes],
		]);
		// One read's credit, prepared before the feeder starts.
		expect(g.prepares).toEqual([[key, 1]]);
		expect(g.parked).toBe(true);
		g.push(key, null);
		expect((await pending).done).toBe(true);
	});

	it("demultiplexes one crossing's entries into each stream, in order", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const a = feedable();
		const b = feedable();
		const oa = ownerFor({ read: async () => null });
		const ob = ownerFor({ read: async () => null });
		const ra = pump.attach(a.handle, oa.owner).getReader();
		const rb = pump.attach(b.handle, ob.owner).getReader();
		const pa = readWithTimeout(ra, READ_MS, "pa");
		await tick();
		const pb = readWithTimeout(rb, READ_MS, "pb");
		await tick();
		expect(a.feeds[0]?.[0]).toBe(7);
		const ka = a.feeds[0]?.[1] as number;
		const kb = b.feeds[0]?.[1] as number;
		expect(ka).not.toBe(kb);
		g.push(
			ka,
			new Uint8Array([1]),
			kb,
			new Uint8Array([2, 2]),
			ka,
			new Uint8Array([3]),
		);
		expect(Array.from((await pa).value ?? [])).toEqual([1]);
		expect(Array.from((await pb).value ?? [])).toEqual([2, 2]);
		// The second chunk for a is queued in its stream, not lost.
		expect(
			Array.from((await readWithTimeout(ra, READ_MS, "ra.read()")).value ?? []),
		).toEqual([3]);
		g.push(ka, null, kb, null);
		expect((await readWithTimeout(ra, READ_MS, "ra.read()")).done).toBe(true);
		expect((await readWithTimeout(rb, READ_MS, "rb.read()")).done).toBe(true);
		expect(oa.events).toEqual(["bytes:1", "bytes:1", "end"]);
		expect(ob.events).toEqual(["bytes:2", "end"]);
		await tick();
		expect(pump.size).toBe(0);
	});

	it("counts crossings, entries and bytes on its instrument", async () => {
		__TESTING__.resetReadGroupDiagnosticsForTests();
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const a = feedable();
		const b = feedable();
		const ra = pump
			.attach(a.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		const rb = pump
			.attach(b.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		const pa = readWithTimeout(ra, READ_MS, "pa");
		await tick();
		const pb = readWithTimeout(rb, READ_MS, "pb");
		await tick();
		const ka = a.feeds[0]?.[1] as number;
		const kb = b.feeds[0]?.[1] as number;
		g.push(ka, new Uint8Array(3), kb, new Uint8Array(5), ka, null);
		await pa;
		await pb;
		g.push(kb, null);
		await readWithTimeout(ra, READ_MS, "ra.read()");
		await readWithTimeout(rb, READ_MS, "rb.read()");
		expect(__TESTING__.readGroupDiagnosticsSnapshotForTests()).toEqual({
			crossings: 2,
			entries: 4,
			dataEntries: 2,
			terminalEntries: 2,
			bytes: 8,
			batchedEntries: 0,
			nativeDataEntries: 0,
			maxEntryBytes: 5,
			maxEntriesPerCrossing: 3,
			meanEntriesPerCrossing: 2,
		});
	});

	it("grants one read per outstanding pull and at most one read ahead (backpressure)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const first = readWithTimeout(r, READ_MS, "first");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		expect(g.prepares).toEqual([[key, 1]]);
		// The read is answered, and another may wait without a pull to say so
		// (Bun pulls once for several waiting reads): one more read's credit
		// (1 - 400 + 400).
		g.push(key, new Uint8Array(400));
		expect((await first).value?.byteLength).toBe(400);
		await tick();
		expect(g.grants).toEqual([[key, 400]]);
		expect(pump.heldBytes()).toBe(0);
		// Nobody waited for that read's chunk: it stays in the readable's
		// queue and no further credit follows, however long the consumer stalls.
		g.push(key, new Uint8Array(100));
		await tick();
		await tick();
		expect(pump.heldBytes()).toBe(100);
		expect(g.grants).toEqual([[key, 400]]);
		// The next read takes the queued chunk without a grant; the one after
		// it is the next grant.
		expect(
			(await readWithTimeout(r, READ_MS, "second")).value?.byteLength,
		).toBe(100);
		await tick();
		expect(g.grants).toEqual([[key, 400]]);
		const third = readWithTimeout(r, READ_MS, "third");
		await tick();
		expect(g.grants).toEqual([
			[key, 400],
			[key, 100],
		]);
		g.push(key, null);
		expect((await third).done).toBe(true);
	});

	it("serves every one of several concurrent reads, default and BYOB", async () => {
		for (const mode of ["default", "byob"] as const) {
			const g = fakeGroup();
			const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
			const f = feedable();
			const o = ownerFor({ read: async () => null });
			const readable = pump.attach(f.handle, o.owner);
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
			await tick();
			const key = f.feeds[0]?.[1] as number;
			const got: number[] = [];
			// The native feeder reads only on credit: every waiting read must
			// have been granted one before its chunk can exist.
			const credit = (delivered: number) =>
				g.prepares.reduce((sum, [, c]) => sum + c, 0) +
				g.grants.reduce((sum, [, c]) => sum + c, 0) -
				delivered;
			for (let i = 0; i < reads.length; i++) {
				expect(credit(i)).toBe(1);
				g.push(key, Uint8Array.of(i + 1));
				got.push((await reads[i])?.value?.[0] ?? -1);
				await tick();
			}
			expect(got).toEqual([1, 2, 3, 4, 5]);
		}
	});

	it("detaches an attached-but-never-read stream when its owner releases it (C-B1)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const readable = pump.attach(f.handle, o.owner);
		expect(pump.size).toBe(1);
		o.release();
		expect(pump.size).toBe(0);
		expect(f.feeds).toEqual([]);
		expect(g.prepares).toEqual([]);
		expect(g.cancels).toEqual([]);
		// The readable is settled, not left hanging.
		expect(
			(
				await readWithTimeout(
					readable.getReader(),
					READ_MS,
					"readable.getReader().read()",
				)
			).done,
		).toBe(true);
	});

	it("never reuses a key that is still attached or still feeding (A-N1)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const a = feedable();
		const ra = pump
			.attach(a.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		const pa = readWithTimeout(ra, READ_MS, "pa");
		await tick();
		expect(a.feeds[0]?.[1]).toBe(1);
		// A cancel detaches the sink, but its native feeder has not resolved.
		await within(ra.cancel("stop"), "ra.cancel('stop')");
		await pa;
		const b = feedable();
		pump.setNextKeyForTests(0xffff_ffff);
		void abandonedRead(
			pump
				.attach(b.handle, ownerFor({ read: async () => null }).owner)
				.getReader(),
		);
		const c = feedable();
		const rc = pump
			.attach(c.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		void abandonedRead(rc);
		await tick();
		expect(b.feeds[0]?.[1]).toBe(0xffff_ffff);
		// Wrapped past 0, and past key 1 whose feeder is still running.
		expect(c.feeds[0]?.[1]).toBe(2);
		// Once key 1's feeder resolves, the key is free again.
		a.finish(null);
		await tick();
		pump.setNextKeyForTests(1);
		const d = feedable();
		void abandonedRead(
			pump
				.attach(d.handle, ownerFor({ read: async () => null }).owner)
				.getReader(),
		);
		await tick();
		expect(d.feeds[0]?.[1]).toBe(1);
	});

	it("errors the stream when its key cannot be prepared", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		g.failPrepare();
		const f = feedable();
		const r = pump
			.attach(f.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		await expect(readWithTimeout(r, READ_MS, "r.read()")).rejects.toThrow(
			"mapped:E_INVALID_ARGUMENT",
		);
		expect(f.feeds).toEqual([]);
		expect(pump.size).toBe(0);
	});

	it("errors only the stream whose entry carries an error code", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const a = feedable();
		const b = feedable();
		const oa = ownerFor({ read: async () => null });
		const ob = ownerFor({ read: async () => null });
		const ra = pump.attach(a.handle, oa.owner).getReader();
		const rb = pump.attach(b.handle, ob.owner).getReader();
		const pa = readWithTimeout(ra, READ_MS, "pa");
		await tick();
		const pb = readWithTimeout(rb, READ_MS, "pb");
		await tick();
		const ka = a.feeds[0]?.[1] as number;
		const kb = b.feeds[0]?.[1] as number;
		g.push(ka, "E_STREAM_RESET", kb, new Uint8Array([5]));
		await expect(pa).rejects.toThrow("mapped:E_STREAM_RESET");
		expect(Array.from((await pb).value ?? [])).toEqual([5]);
		expect(oa.events).toEqual(["error:E_STREAM_RESET"]);
	});

	it("contains a delivery that throws to its own stream", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const a = feedable();
		const b = feedable();
		const oa = ownerFor({ read: async () => null });
		oa.owner.onBytes = () => {
			throw new Error("app hook threw");
		};
		const ob = ownerFor({ read: async () => null });
		const ra = pump.attach(a.handle, oa.owner).getReader();
		const rb = pump.attach(b.handle, ob.owner).getReader();
		const pa = readWithTimeout(ra, READ_MS, "pa");
		await tick();
		const pb = readWithTimeout(rb, READ_MS, "pb");
		await tick();
		const ka = a.feeds[0]?.[1] as number;
		const kb = b.feeds[0]?.[1] as number;
		g.push(ka, new Uint8Array([1]), kb, new Uint8Array([2]));
		await expect(pa).rejects.toThrow("mapped:app hook threw");
		// The rest of the batch still landed on the other stream.
		expect(Array.from((await pb).value ?? [])).toEqual([2]);
		// The failed stream's still-running feeder is told to stop (r2 N7b).
		expect(g.cancels).toEqual([ka]);
	});

	it("cancels a started feeder and drops its late entries", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		await within(r.cancel("stop"), "r.cancel('stop')");
		expect((await pending).done).toBe(true);
		expect(g.cancels).toEqual([key]);
		expect(o.events).toEqual(["cancel:stop"]);
		g.push(key, new Uint8Array([1]));
		await tick();
		expect(o.events).toEqual(["cancel:stop"]);
	});

	it("cancels an unread stream without ever starting a feeder", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		await within(
			pump.attach(f.handle, o.owner).cancel("stop"),
			"pump.attach(f.handle, o.owner).cancel('stop')",
		);
		expect(f.feeds).toEqual([]);
		expect(g.cancels).toEqual([]);
		expect(o.events).toEqual(["cancel:stop"]);
		expect(pump.size).toBe(0);
	});

	it("settles a waiting read when the owner is released mid-read (data arrives)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		o.release();
		g.push(key, new Uint8Array([1]));
		expect((await pending).done).toBe(true);
		// The feeder was still running, so it is told to stop.
		expect(g.cancels).toEqual([key]);
		expect(o.events).toEqual([]);
		expect(pump.size).toBe(0);
		// The late entry never lands in a queue the stopped pump leaves.
		expect(g.queued).toBe(0);
	});

	it("drains a backlog past the per-crossing cap before it stops (r3 A-B1)", async () => {
		__TESTING__.setReadGroupMaxEntriesForTests(2);
		try {
			const g = fakeGroup();
			const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
			const crossings: number[] = [];
			const originalNext = g.group.next;
			g.group.next = async (max) => {
				const entries = await originalNext(max);
				if (entries?.length) crossings.push(entries.length / 2);
				return entries;
			};
			const streams = Array.from({ length: 5 }, () => {
				const f = feedable();
				const o = ownerFor({ read: async () => null });
				const r = pump.attach(f.handle, o.owner).getReader();
				return {
					f,
					o,
					pending: readWithTimeout(r, READ_MS, "released read"),
				};
			});
			await tick();
			// Every feeder has ended natively (so a release sends no cancel)...
			for (const s of streams) s.f.finish(null);
			await tick();
			expect(pump.feeding).toBe(0);
			// ...its last entries were queued while the loop was busy, and the
			// session then closed: every stream is released in one go.
			for (const s of streams) s.o.release();
			g.enqueue(
				...streams.flatMap((s) => [
					s.f.feeds[0]?.[1] as number,
					new Uint8Array(3),
				]),
				...streams.flatMap((s) => [s.f.feeds[0]?.[1] as number, null]),
			);
			expect(g.queued).toBe(10);
			for (const s of streams)
				expect((await within(s.pending, "released read")).done).toBe(true);
			// Five crossings of two, not one: the tail is drained, then the
			// pump stops.
			for (let i = 0; i < 10 && (g.queued > 0 || g.parked); i++) await tick();
			expect(g.queued).toBe(0);
			expect(crossings, "five bounded group crossings").toEqual([
				2, 2, 2, 2, 2,
			]);
			expect(g.parked).toBe(false);
			expect(pump.size).toBe(0);
		} finally {
			__TESTING__.setReadGroupMaxEntriesForTests(4096);
		}
	});

	it("cancels the last stream's feeder before the pump stops (r2 A-B1)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		for (const how of ["release", "cancel"] as const) {
			const f = feedable();
			const o = ownerFor({ read: async () => null });
			const r = pump.attach(f.handle, o.owner).getReader();
			const pending = readWithTimeout(r, READ_MS, "pending");
			await tick();
			const key = f.feeds[0]?.[1] as number;
			g.order.length = 0;
			if (how === "release") o.release();
			else await within(r.cancel("stop"), "cancel the last stream");
			expect((await within(pending, `pending (${how})`)).done).toBe(true);
			// Cancel first, then the wake that lets the pump stop.
			expect(g.order).toEqual([`cancel:${key}`, "wake"]);
			await tick();
			expect(g.parked).toBe(false);
			// The in-flight read wins the race with the abort: dropped.
			g.push(key, new Uint8Array(1400));
			expect(g.queued).toBe(0);
			f.finish(null);
			await tick();
			expect(pump.feeding).toBe(0);
		}
	});

	it("does not cancel a released stream whose feeder already resolved", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		// The native feeder ended (its terminal entry still in flight).
		f.finish(null);
		await tick();
		o.release();
		expect((await pending).done).toBe(true);
		// Only running feeders are cancelled: the key may be reused.
		expect(g.cancels).toEqual([]);
		expect(pump.size).toBe(0);
	});

	it("settles a waiting read when the owner is released mid-read (the read aborts)", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		o.release();
		// The release settles the reader and stops the running feeder at
		// once; disposal then aborts its native read (the feeder's last
		// entry), which is dropped.
		g.push(key, "E_STREAM_RESET");
		expect((await pending).done).toBe(true);
		expect(g.cancels).toEqual([key]);
		expect(o.events).toEqual([]);
		expect(pump.size).toBe(0);
	});

	it("closes at the first read when the owner was released before it", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		o.release();
		expect((await readWithTimeout(r, READ_MS, "r.read()")).done).toBe(true);
		expect(f.feeds).toEqual([]);
	});

	it("surfaces a feeder that could not start as a stream error", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		f.finish("E_INVALID_ARGUMENT: unknown read group");
		await expect(pending).rejects.toThrow("mapped:E_INVALID_ARGUMENT");
	});

	it("stops pumping (wakes the pending next) when its last feeder ends", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const f = feedable();
		const o = ownerFor({ read: async () => null });
		const r = pump.attach(f.handle, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		const key = f.feeds[0]?.[1] as number;
		expect(g.parked).toBe(true);
		g.push(key, null);
		expect((await pending).done).toBe(true);
		await tick();
		await tick();
		expect(g.wakes).toBe(1);
		expect(g.parked).toBe(false);
	});

	it("falls back to the direct readable for a handle that cannot feed", async () => {
		const g = fakeGroup();
		const pump = new __TESTING__.ReadGroupPumpForTests(g.group);
		const h = scriptedHandle();
		const o = ownerFor(h.handle);
		const r = pump.attach(h.handle as never, o.owner).getReader();
		const pending = readWithTimeout(r, READ_MS, "pending");
		await tick();
		h.settle(new Uint8Array([4]));
		expect(Array.from((await pending).value ?? [])).toEqual([4]);
		expect(pump.size).toBe(0);
	});
});

describe("read group knob", () => {
	it("parses: off only for 0", () => {
		expect(parseReadGroupEnabled(undefined)).toBe(true);
		expect(parseReadGroupEnabled("")).toBe(true);
		expect(parseReadGroupEnabled("1")).toBe(true);
		expect(parseReadGroupEnabled("invalid")).toBe(true);
		expect(parseReadGroupEnabled("0")).toBe(false);
		expect(parseReadGroupEnabled(" 0 "), "only literal zero disables").toBe(
			true,
		);
	});

	const config = async (env: Record<string, string | undefined>) =>
		childResult(
			await runChild(
				`const { __TESTING__ } = await import(INTERNAL_MODULE);
				 report(__TESTING__.readGroupConfigForTests());`,
				env,
			),
		);

	it("is on by default", async () => {
		// `active`: the loaded addon really has the group, so default-on is
		// not silently the direct pull.
		expect(await config({ WEBTRANSPORT_STREAM_READ_GROUP: undefined })).toEqual(
			{ enabled: true, active: true },
		);
	});

	it("is turned off by WEBTRANSPORT_STREAM_READ_GROUP=0", async () => {
		expect(await config({ WEBTRANSPORT_STREAM_READ_GROUP: "0" })).toEqual({
			enabled: false,
			active: false,
		});
	});

	it("keeps the group active for whitespace-padded zero", async () => {
		expect(
			await config({ WEBTRANSPORT_STREAM_READ_GROUP: " 0 " }),
			"padded zero is not opt-out",
		).toEqual({ enabled: true, active: true });
	});

	it("stays on for 1", async () => {
		expect(await config({ WEBTRANSPORT_STREAM_READ_GROUP: "1" })).toEqual({
			enabled: true,
			active: true,
		});
	});
});
