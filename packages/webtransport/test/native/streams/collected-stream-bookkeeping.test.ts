import { expect, test } from "bun:test";
import { AsyncLocalStorage } from "node:async_hooks";
import { ReadGroupPump } from "../../../src/native/recv/read-group-pump.js";
import { sessionWebStreams } from "../../../src/native/server/server-internals.js";
import { ServerSessionStreams } from "../../../src/native/session/server-session-streams.js";
import { SessionIdleStreams } from "../../../src/native/session/session-idle.js";
import { SessionStreams } from "../../../src/native/streams/session-streams.js";
import { WT_ENDED_WITH_SESSION } from "../../../src/native/streams/stream-common.js";
import { SendStream } from "../../../src/native/streams/streams.js";
import { StreamActivity } from "../../../src/shared/stream-idle.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";
import {
	fakeGroup,
	feedable,
	ownerFor,
	tick,
} from "../../helpers/native-readable-setup.js";

type Registration = {
	target: WeakKey;
	notify(): void;
	/** True if the owner left this finalizer registered after explicit cleanup. */
	unregister(): boolean;
};

/** Capture registrations from ordinary opens, including lazy registries.
 * The test holds targets so a size/count read cannot prune a missed entry. */
function testFinalizers(
	name: string,
	run: (take: () => Registration[]) => void | Promise<void>,
) {
	test.serial(name, async () => {
		const registrations: Registration[] = [];
		const scope = new AsyncLocalStorage<true>();
		const Original = globalThis.FinalizationRegistry;
		globalThis.FinalizationRegistry = class<H> extends Original<H> {
			constructor(private readonly cleanup: (holding: H) => void) {
				super(cleanup);
			}
			override register(target: WeakKey, holding: H, token?: WeakKey): void {
				super.register(target, holding, token);
				if (scope.getStore())
					registrations.push({
						target,
						notify: () => this.cleanup(holding),
						unregister: () => token === undefined || this.unregister(token),
					});
			}
		};
		try {
			await scope.run(true, run, () => registrations.splice(0));
		} finally {
			globalThis.FinalizationRegistry = Original;
			scope.disable();
		}
	});
}

testFinalizers(
	"collecting a Node stream removes its end notification and keeps its handle registered",
	async (take) => {
		const streams = new SessionStreams();
		const handle = {
			disposed: 0,
			dispose() {
				this.disposed++;
			},
		};
		const stream = streams.track(
			new SendStream({ handleId: 1, nativeHandle: handle }),
			handle,
		);
		const records = take();
		expect(records.length).toBeGreaterThan(0);
		for (const r of records) if (r.target === stream) r.notify();
		expect(streams.trackedHandleCount).toBe(1);
		const wire = Promise.withResolvers<void>();
		streams.end(wire.promise);
		expect(stream[WT_ENDED_WITH_SESSION]()).toBe(false);
		expect(handle.disposed).toBe(0);
		wire.resolve();
		await wire.promise;
		expect(handle.disposed).toBe(1);
		const handles = records.filter((r) => r.target === handle);
		expect(handles).toHaveLength(1);
		expect(handles[0]?.unregister()).toBe(false);
	},
);

testFinalizers(
	"opened portable resources leave on collection or close and a pending read drains",
	async (take) => {
		const disposed: number[] = [];
		const reading = Promise.withResolvers<void>();
		const eof = Promise.withResolvers<null>();
		let id = 0;
		const handle = {
			createUniStream: async () => {
				const streamId = ++id;
				return { dispose: () => disposed.push(streamId) };
			},
			createBidiStream: async () => ({
				read: () => {
					reading.resolve();
					return eof.promise;
				},
				dispose: () => disposed.push(4),
			}),
		};
		const streams = new ServerSessionStreams(
			handle as never,
			2000,
			() => false,
			new SessionIdleStreams(handle as never),
			Promise.resolve(),
		);
		const facade = {};
		streams.registerWebOpens(facade);
		const open = () =>
			withTimeout(
				sessionWebStreams(facade).createUnidirectionalStream(),
				2000,
				"server stream open",
			);
		const dropped = await open();
		const collected = take();
		expect(collected.length).toBeGreaterThan(0);
		const closed = await open();
		const closedRecords = take();
		expect(closedRecords.length).toBeGreaterThan(0);
		const live = await open();
		const liveRecords = take();
		expect(liveRecords.length).toBeGreaterThan(0);
		const draining = await withTimeout(
			sessionWebStreams(facade).createBidirectionalStream(),
			2000,
			"server bidi open",
		);
		await withTimeout(closed.close(), 2000, "explicit stream close");
		expect(disposed).toEqual([2]);
		for (const r of closedRecords) expect(r.unregister()).toBe(false);
		for (const r of collected) r.notify();
		const read = readWithTimeout(
			draining.readable.getReader(),
			2000,
			"server bidi read",
		);
		await withTimeout(reading.promise, 2000, "native read started");
		streams.end();
		await tick();
		const beforeEof = [...disposed];
		eof.resolve(null);
		expect((await read).done).toBe(true);
		await tick();
		expect(beforeEof).toEqual([2, 3]);
		expect(disposed).toEqual([2, 3, 4]);
		for (const r of liveRecords) expect(r.unregister()).toBe(false);
		await expect(
			withTimeout(live.close(), 2000, "ended stream close"),
		).rejects.toMatchObject({
			code: "E_SESSION_CLOSED",
		});
		await withTimeout(dropped.close(), 2000, "cleanup of simulated collection");
	},
);

testFinalizers(
	"an unstarted read-group registration is removed on collection while a feeder continues",
	async (take) => {
		const group = fakeGroup();
		const pump = new ReadGroupPump(group.group);
		const dropped = pump.attach(
			feedable().handle,
			ownerFor({ read: async () => null }).owner,
		);
		const collected = take();
		expect(collected.length).toBeGreaterThan(0);
		const active = feedable();
		const reader = pump
			.attach(active.handle, ownerFor({ read: async () => null }).owner)
			.getReader();
		const started = take();
		expect(started.length).toBeGreaterThan(0);
		const read = readWithTimeout(reader, 2000, "active feeder");
		await tick();
		const stillRegistered = started.some((record) => record.unregister());
		for (const r of [...collected, ...started]) r.notify();
		const attached = pump.size;
		const key = active.feeds[0]?.[1];
		if (key === undefined) throw new Error("active feeder did not start");
		group.push(key, Uint8Array.of(7), key, null);
		expect((await read).value).toEqual(Uint8Array.of(7));
		expect(
			(await readWithTimeout(reader, 2000, "active feeder end")).done,
		).toBe(true);
		active.finish(null);
		await withTimeout(
			dropped.cancel(),
			2000,
			"cleanup of simulated collection",
		);
		expect(attached).toBe(1);
		expect(stillRegistered).toBe(false);
	},
);

testFinalizers(
	"an idle owner's late cleanup preserves the replacement for its activity",
	(take) => {
		const idle = new SessionIdleStreams(
			{
				id: "s",
				peerIp: "127.0.0.1",
				peerPort: 0,
				metricsSnapshot: () => ({ streamsActive: 0 }),
			},
			{ thresholdMs: 1, streamCap: 1, debug: false },
		);
		const activity = new StreamActivity();
		idle.add(activity, {});
		const old = take();
		expect(old.length).toBeGreaterThan(0);
		idle.add(activity, {});
		const replacement = take();
		expect(replacement.length).toBeGreaterThan(0);
		activity.at = Number.NEGATIVE_INFINITY;
		for (const r of old) {
			expect(r.unregister()).toBe(false);
			r.notify();
		}
		expect(idle.count()).toBe(1);
		for (const r of replacement) r.notify();
		expect(idle.count()).toBe(0);
	},
);
