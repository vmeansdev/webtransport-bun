/**
 * A session keeps the native handle of each stream it handed out so its end
 * can dispose the ones still alive once the connection closed. A stream that
 * closed before the session ended and released its handle itself leaves that
 * set: until 1.0.0 every such stream left one entry behind until the session
 * ended, and the end disposed its handle a second time. A stream that ended
 * with its session keeps the entry, since it leaves its handle to the end.
 */
import { describe, expect, test } from "bun:test";
import { SessionStreams } from "../../../src/native/streams/session-streams.js";
import {
	RecvStream,
	SendStream,
	WT_SESSION_END,
} from "../../../src/native/streams/streams.js";
import { withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

const WAIT_MS = 2000;

function countingHandle() {
	const handle = {
		disposed: 0,
		read: async () => nativeFailure("E_SESSION_CLOSED"),
		write: async () => null,
		reset: () => {},
		stopSending: () => {},
		dispose: () => {
			handle.disposed++;
		},
	};
	return handle;
}

function closed(stream: NodeJS.EventEmitter) {
	return withTimeout(
		new Promise<void>((resolve) => stream.once("close", () => resolve())),
		WAIT_MS,
		"close",
	);
}

describe("SessionStreams native handles", () => {
	test("collected handles leave a live session and independently held handles survive to wire close", async () => {
		const streams = new SessionStreams();
		const retained: ReturnType<typeof countingHandle>[] = [];
		const collections = { handle: 0, streamWithRetainedHandle: 0 };
		const probe = new FinalizationRegistry<keyof typeof collections>(
			(kind) => collections[kind]++,
		);
		const total = 64;
		for (let i = 0; i < total; i++) {
			const handle = countingHandle();
			const stream = streams.track(
				new RecvStream({ handleId: i, nativeHandle: handle }),
				handle,
			);
			if (i % 2 === 0) {
				retained.push(handle);
				probe.register(stream, "streamWithRetainedHandle", streams);
			} else {
				probe.register(handle, "handle", streams);
			}
		}
		expect(streams.trackedHandleCount).toBe(total);
		// The engine can keep some targets alive. Only confirmed collections
		// reduce the upper bound, and the two finalizers can run on separate turns.
		const deadline = performance.now() + 5000;
		while (performance.now() < deadline) {
			await Bun.sleep(10);
			Bun.gc(true);
			await Bun.sleep(0);
			if (
				collections.handle > 0 &&
				collections.streamWithRetainedHandle > 0 &&
				streams.trackedHandleCount <= total - collections.handle
			)
				break;
		}
		probe.unregister(streams);
		expect(collections.handle).toBeGreaterThan(0);
		expect(collections.streamWithRetainedHandle).toBeGreaterThan(0);
		expect(streams.trackedHandleCount).toBeLessThanOrEqual(
			total - collections.handle,
		);
		expect(streams.trackedHandleCount).toBeGreaterThanOrEqual(retained.length);

		const wire = Promise.withResolvers<void>();
		streams.end(wire.promise);
		await Bun.sleep(0);
		expect(retained.every((handle) => handle.disposed === 0)).toBe(true);
		wire.resolve();
		await Bun.sleep(0);
		expect(retained.every((handle) => handle.disposed === 1)).toBe(true);
	}, 12000);

	test("a stream closed before the session ended leaves the handle set", async () => {
		const streams = new SessionStreams();
		const handles = Array.from({ length: 50 }, countingHandle);
		for (const [i, handle] of handles.entries()) {
			const stream = streams.track(
				new SendStream({ handleId: i, nativeHandle: handle }),
				handle,
			);
			stream.on("error", () => {});
			const done = closed(stream);
			stream.destroy();
			await done;
		}
		expect(streams.trackedHandleCount).toBe(0);
		streams.end(Promise.resolve());
		await Bun.sleep(0);
		expect(handles.map((h) => h.disposed)).toEqual(Array(50).fill(1));
	});

	test("a stream that ended with its session leaves its handle to the end", async () => {
		const streams = new SessionStreams();
		const handle = countingHandle();
		const stream = streams.track(
			new RecvStream({ handleId: 1, nativeHandle: handle }),
			handle,
		);
		stream.on("error", () => {});
		const done = closed(stream);
		// Its own read fails with E_SESSION_CLOSED: it ends with its session.
		stream.resume();
		await done;
		expect(handle.disposed).toBe(0);
		expect(streams.trackedHandleCount).toBe(1);
		streams.end(Promise.resolve());
		await Bun.sleep(0);
		expect(handle.disposed).toBe(1);
	});

	test("a stream the session's end ended keeps no entry after the end", async () => {
		const streams = new SessionStreams();
		const handle = countingHandle();
		const stream = streams.track(
			new SendStream({ handleId: 2, nativeHandle: handle }),
			handle,
		);
		stream[WT_SESSION_END]();
		streams.end(Promise.resolve());
		expect(streams.trackedHandleCount).toBe(0);
		stream.destroy();
		await Bun.sleep(0);
		expect(handle.disposed).toBe(1);
	});
});
