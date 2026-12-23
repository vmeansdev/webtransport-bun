/**
 * The raw addon stream handle, called the way a direct addon caller would
 * call it rather than through the package (which always passes a fresh
 * SharedArrayBuffer and serializes reads). The sink must refuse a buffer
 * that can be detached under it, and a read racing a direct read in flight
 * must report the read-active code, not a reset.
 */

import { describe, expect, it } from "bun:test";
import { createServer, DEFAULT_LIMITS } from "../../src/index.js";
import { __TESTING__ } from "../../src/internal.js";
import type { SinkCapableNativeHandle } from "../../src/sink/sink.js";
import { SINK_DATA_OFFSET } from "../../src/sink/sink-layout.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";

type RawHandle = SinkCapableNativeHandle & {
	read(): Promise<Uint8Array | Error | null>;
	feedReadGroup(id: number, key: number, max: number): Promise<Error | null>;
};

const addon = __TESTING__.nativeAddonForTests as unknown as {
	connect: (...args: unknown[]) => void;
	takeClientSession(id: string): object | undefined;
	sinkBufferRefsLiveForTests(): number;
};

const RING_BYTES = 65536;
const SINK_OPTIONS = {
	dataCapacity: RING_BYTES,
	dropNewest: false,
	wallClock: false,
};

/** One raw read, bounded. The handle has no cancel, so a timeout only fails the test. */
function boundedRead(
	raw: RawHandle,
	label: string,
): Promise<Uint8Array | Error | null> {
	return readWithTimeout(raw as never, 5000, label) as Promise<never>;
}

type Pair = {
	raw: RawHandle;
	/** Write to the client from the server's end of the stream. */
	send(bytes: Uint8Array): Promise<void>;
	close(): Promise<void>;
};

/**
 * A client bidi stream whose raw addon handle is captured as the session
 * creates it, and the server's end of the same stream.
 */
async function rawStreamPair(): Promise<Pair> {
	const peers: WritableStreamDefaultWriter<Uint8Array>[] = [];
	const server = createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: async (session) => {
			const iterator =
				session.incomingBidirectionalStreams[Symbol.asyncIterator]();
			const next = await nextWithTimeout(iterator, 10_000, "server accept");
			if (next.done) return;
			const { writable } = next.value as {
				writable: WritableStream<Uint8Array>;
			};
			peers.push(writable.getWriter());
		},
	});
	const captured: RawHandle[] = [];
	const capturing = {
		connect: (...args: unknown[]) => addon.connect(...args),
		takeClientSession(id: string) {
			const session = addon.takeClientSession(id);
			if (!session) return session;
			return new Proxy(session, {
				get(target, key) {
					const value = Reflect.get(target, key);
					if (typeof value !== "function") return value;
					if (key !== "createBidiStream") return value.bind(target);
					return async (...args: unknown[]) => {
						const handle = await value.apply(target, args);
						if (handle && typeof handle === "object") captured.push(handle);
						return handle;
					};
				},
			});
		},
	};
	const optsJson = JSON.stringify({
		limits: DEFAULT_LIMITS,
		tls: { insecureSkipVerify: true },
	});
	const session = await __TESTING__.connectWithNativeForTests(
		capturing as never,
		`https://127.0.0.1:${server.address.port}`,
		optsJson,
	);
	const stream = await session.createBidirectionalStream();
	// The server only sees a client stream once it carries a byte.
	stream.write(Buffer.from([0]));
	const peer = await waitFor(
		() => peers[0],
		(found) => found !== undefined,
		5000,
		20,
		"server stream",
	);
	if (!peer) throw new Error("the server accepted no stream");
	const raw = captured[0];
	if (!raw) throw new Error("the session created no raw handle");
	return {
		raw,
		send: (bytes) => withTimeout(peer.write(bytes), 5000, "server write"),
		async close() {
			session.close();
			await server.close();
		},
	};
}

describe("native stream handle called directly", () => {
	it("openReadSink refuses a detachable ArrayBuffer and gives the stream back", async () => {
		const baseline = addon.sinkBufferRefsLiveForTests();
		const pair = await rawStreamPair();
		try {
			const plain = new Uint8Array(
				new ArrayBuffer(SINK_DATA_OFFSET + RING_BYTES),
			);
			const plainRefusal = pair.raw.openReadSink(plain, SINK_OPTIONS);
			expect(
				plainRefusal,
				"a detachable ArrayBuffer must be refused",
			).toBeTypeOf("string");
			expect(plainRefusal).toMatch(/^E_SINK_BAD_BUFFER: .*SharedArrayBuffer/);
			const resizable = new Uint8Array(
				new ArrayBuffer(SINK_DATA_OFFSET + RING_BYTES, {
					maxByteLength: 2 * (SINK_DATA_OFFSET + RING_BYTES),
				}),
			);
			const resizableRefusal = pair.raw.openReadSink(resizable, SINK_OPTIONS);
			expect(
				resizableRefusal,
				"a resizable ArrayBuffer must be refused",
			).toBeTypeOf("string");
			expect(resizableRefusal).toMatch(
				/^E_SINK_BAD_BUFFER: .*SharedArrayBuffer/,
			);
			expect(addon.sinkBufferRefsLiveForTests()).toBe(baseline);
			// Nothing was written into the refused buffer.
			expect(plain.every((byte) => byte === 0)).toBe(true);

			// The refusal rolled the claim back: the same stream still takes a
			// shared buffer, and the sink fills it.
			const shared = new Uint8Array(
				new SharedArrayBuffer(SINK_DATA_OFFSET + RING_BYTES),
			);
			const opened = pair.raw.openReadSink(shared, SINK_OPTIONS);
			expect(opened).toMatchObject({ dataCapacity: RING_BYTES });
			expect(addon.sinkBufferRefsLiveForTests()).toBe(baseline + 1);
			await pair.send(new TextEncoder().encode("hello"));
			const stats = await waitFor(
				() => pair.raw.sinkStats(),
				(seen) => (seen?.bytesIn ?? 0) >= 5,
				5000,
				20,
				"sink bytes",
			);
			expect(stats?.bytesIn).toBe(5);
			expect(await boundedRead(pair.raw, "sink-owned read")).toMatchObject({
				code: "E_SINK_ACTIVE",
			});

			pair.raw.sinkCloseBegin();
			expect(await pair.raw.sinkWaitExit(5000)).toBe(true);
			expect(pair.raw.sinkReleaseBuffer()).toBe(true);
			expect(addon.sinkBufferRefsLiveForTests()).toBe(baseline);
		} finally {
			await pair.close();
		}
	}, 20_000);

	it("feedReadGroup names an unknown group as an error with a code", async () => {
		const pair = await rawStreamPair();
		try {
			const fed = pair.raw.feedReadGroup(0xffff_ffff, 1, 0);
			const failure = await withTimeout(fed, 5000, "feeder");
			expect(failure).toBeInstanceOf(Error);
			expect(failure).toMatchObject({ code: "E_INVALID_ARGUMENT" });
		} finally {
			await pair.close();
		}
	}, 20_000);

	it("a read racing a direct read in flight reports E_SINK_READ_ACTIVE", async () => {
		const pair = await rawStreamPair();
		try {
			// Nothing is pending, so whichever read claims the stream first
			// parks holding it, and the other one is refused.
			const reads = [
				boundedRead(pair.raw, "first racing read"),
				boundedRead(pair.raw, "second racing read"),
			];
			const refused = await withTimeout(
				Promise.race(
					reads.map((read, at) => read.then((value) => ({ at, value }))),
				),
				5000,
				"racing read",
			);
			expect(refused.value).toMatchObject({ code: "E_SINK_READ_ACTIVE" });
			const inFlight = reads[1 - refused.at] as Promise<unknown>;

			// The read in flight is unaffected, and a later read is served.
			await pair.send(Uint8Array.of(7));
			expect(await withTimeout(inFlight, 5000, "read in flight")).toEqual(
				Uint8Array.of(7),
			);
			await pair.send(Uint8Array.of(8));
			expect(await boundedRead(pair.raw, "next read")).toEqual(
				Uint8Array.of(8),
			);
		} finally {
			await pair.close();
		}
	}, 20_000);
});
