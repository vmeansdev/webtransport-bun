/**
 * Native stream sink: the SharedArrayBuffer pin taken at `openReadSink` must be
 * given back whenever the sink ends, whether or not the app ever calls
 * `sink.close()`. The addon's live-reference counter is the witness; every
 * scenario waits for it to return to its baseline with a bounded poll.
 */

import { describe, expect, it } from "bun:test";
import { createServer, openReadSink, WT_RESET } from "../../src/index.js";
import { __TESTING__ } from "../../src/internal.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle,
} from "../../src/sink/sink.js";
import { nextWithTimeout } from "../helpers/harness.js";
import { connectWithRetry, nextPort } from "../helpers/network.js";

const addon = __TESTING__.nativeAddonForTests as
	| { sinkBufferRefsLiveForTests?: () => number }
	| undefined;

function liveRefs(): number {
	const read = addon?.sinkBufferRefsLiveForTests;
	if (typeof read !== "function") {
		throw new Error("native addon lacks sinkBufferRefsLiveForTests");
	}
	return read();
}

async function waitForRefs(target: number, deadlineMs = 5000): Promise<number> {
	const deadline = Date.now() + deadlineMs;
	let seen = liveRefs();
	while (seen !== target && Date.now() < deadline) {
		await Bun.sleep(20);
		seen = liveRefs();
	}
	return seen;
}

type Harness = {
	port: number;
	sinks: StreamSinkHandle[];
	nextSink(): Promise<StreamSinkHandle>;
	server: ReturnType<typeof createServer>;
};

/** A server that opens a sink on every incoming bidi stream and never closes it. */
function startSinkServer(portBase: number): Harness {
	const port = nextPort(portBase, 200);
	const sinks: StreamSinkHandle[] = [];
	const waiters: Array<(sink: StreamSinkHandle) => void> = [];
	const server = createServer({
		port,
		tls: { certPem: "", keyPem: "" },
		onSession: async (session) => {
			const iterator =
				session.incomingBidirectionalStreams[Symbol.asyncIterator]();
			for (;;) {
				const next = await nextWithTimeout(
					iterator,
					20_000,
					"sink server accept",
				).catch(() => ({ done: true }) as const);
				if (next.done) return;
				const sink = openReadSink(next.value as never, { ringBytes: 65536 });
				sinks.push(sink);
				waiters.shift()?.(sink);
			}
		},
	});
	return {
		port,
		sinks,
		server,
		nextSink() {
			return new Promise<StreamSinkHandle>((resolve, reject) => {
				const timer = setTimeout(
					() => reject(new Error("sink open timed out")),
					5000,
				);
				waiters.push((sink) => {
					clearTimeout(timer);
					resolve(sink);
				});
			});
		},
	};
}

describe("native stream sink buffer reference lifecycle", () => {
	it("counter is exposed by the addon", () => {
		expect(typeof addon?.sinkBufferRefsLiveForTests).toBe("function");
	});

	it("(a) releases the reference when the stream ends and close() is never called", async () => {
		const baseline = liveRefs();
		const h = startSinkServer(28100);
		const client = await connectWithRetry(`https://127.0.0.1:${h.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const opened = h.nextSink();
			const out = await client.createBidirectionalStream();
			out.write(Buffer.from("fin-without-close"));
			await opened;
			expect(liveRefs()).toBe(baseline + 1);
			out.end();
			expect(await waitForRefs(baseline)).toBe(baseline);
		} finally {
			client.close();
			await h.server.close();
		}
	}, 20_000);

	it("(b) releases the reference when the session closes under an active sink", async () => {
		const baseline = liveRefs();
		const h = startSinkServer(28300);
		const client = await connectWithRetry(`https://127.0.0.1:${h.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const opened = h.nextSink();
			const out = await client.createBidirectionalStream();
			out.write(Buffer.from("session-dies"));
			await opened;
			expect(liveRefs()).toBe(baseline + 1);
			client.close();
			expect(await waitForRefs(baseline)).toBe(baseline);
		} finally {
			client.close();
			await h.server.close();
		}
	}, 20_000);

	it("(c) releases the reference when the peer resets the stream", async () => {
		const baseline = liveRefs();
		const h = startSinkServer(28500);
		const client = await connectWithRetry(`https://127.0.0.1:${h.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const opened = h.nextSink();
			const out = await client.createBidirectionalStream();
			out.write(Buffer.from("about-to-reset"));
			await opened;
			expect(liveRefs()).toBe(baseline + 1);
			(out as unknown as Record<symbol, (code: number) => void>)[WT_RESET]?.(
				42,
			);
			expect(await waitForRefs(baseline)).toBe(baseline);
		} finally {
			client.close();
			await h.server.close();
		}
	}, 20_000);

	it("(d) close() releases on the fast path and a second close() is a no-op", async () => {
		const baseline = liveRefs();
		const h = startSinkServer(28700);
		const client = await connectWithRetry(`https://127.0.0.1:${h.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const opened = h.nextSink();
			const out = await client.createBidirectionalStream();
			out.write(Buffer.from("closed-by-app"));
			const sink = await opened;
			expect(liveRefs()).toBe(baseline + 1);
			await sink.close();
			expect(await waitForRefs(baseline)).toBe(baseline);
			await sink.close();
			expect(liveRefs()).toBe(baseline);
			out.end();
		} finally {
			client.close();
			await h.server.close();
		}
	}, 20_000);

	it("(e) 50 sinks opened and abandoned all give their reference back", async () => {
		const baseline = liveRefs();
		const h = startSinkServer(28900);
		const client = await connectWithRetry(`https://127.0.0.1:${h.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const count = 50;
			for (let i = 0; i < count; i++) {
				const out = await client.createBidirectionalStream();
				out.write(Buffer.from(`abandoned-${i}`));
				out.end();
			}
			const deadline = Date.now() + 10_000;
			while (h.sinks.length < count && Date.now() < deadline) {
				await Bun.sleep(20);
			}
			expect(h.sinks.length).toBe(count);
			expect(await waitForRefs(baseline, 10_000)).toBe(baseline);
		} finally {
			client.close();
			await h.server.close();
		}
	}, 30_000);

	it("(f) a close() that timed out waiting for the task can be retried without double-releasing", async () => {
		let taskExited = false;
		let releases = 0;
		const fake: SinkCapableNativeHandle = {
			openReadSink: () => ({
				dataCapacity: 65536,
				flags: 0,
				monotonicAnchorUs: 0,
				wallAnchorUs: 0,
			}),
			sinkCloseBegin: () => true,
			sinkWaitExit: async () => taskExited,
			sinkReleaseBuffer: () => {
				if (!taskExited) return false;
				releases++;
				return true;
			},
			sinkStats: () => null,
		};
		const sink = openReadSinkOnNativeHandle(fake, { ringBytes: 65536 });
		await sink.close();
		expect(releases).toBe(0);
		taskExited = true;
		await sink.close();
		expect(releases).toBe(1);
		expect(sink.stats()).toEqual({
			state: "closed",
			bytesIn: 0,
			records: 0,
			droppedRecords: 0,
			droppedBytes: 0,
			ringHighWater: 0,
			pendingPartialBytes: 0,
		});
		await sink.close();
		await Promise.all([sink.close(), sink.close()]);
		expect(releases).toBe(1);
	});
});
