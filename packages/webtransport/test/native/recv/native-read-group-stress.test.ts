import { describe, expect, it } from "bun:test";
import { childResult, runChild } from "../../helpers/child.js";
import { guardSrc } from "../../helpers/native-readable-setup.js";

// Real transfers over the W3C surface on both ends: server-accepted bidi and
// uni readables (direct or group-fed), and the client's created-bidi readable
// (direct, fix B), with a BYOB read on the client.
const transferBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);
	const { __TESTING__ } = await import(INTERNAL_MODULE);
	const STREAMS = 8;
	const TOTAL = 132_000;
	const CHUNK = 1000;
	const pattern = (s, i) => (s * 31 + i) % 251;

	async function drain(readable, expected, byob = false) {
        const r = byob ? readable.getReader({mode:"byob"}) : readable.getReader();
        let n = 0;
        for (;;) {
            const { done, value } = await guard(childWait.readWithTimeout(r, 30000, "child pull", byob ? new Uint8Array(777) : undefined), 10_000, "drain read");
            if (done) break;
            for (const byte of value) {
                if (byte !== expected(n, byte)) throw new Error("incorrect stream byte at offset " + n);
                n++;
            }
        }
        return n;
    }

    let resolveServer;
	const serverDone = new Promise((r) => { resolveServer = r; });
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: async (session) => {
			const bidi = session.incomingBidirectionalStreams.getReader();
			const uni = session.incomingUnidirectionalStreams.getReader();
			// Incoming streams can finish their protocol upgrades out of order.
			// Each writer starts with a distinct byte. Claim that identity once.
			const identities = new Map(Array.from({ length: STREAMS }, (_, id) => [pattern(id, 0), id]));
			const work = [];
			for (let s = 0; s < STREAMS; s++) {
				const { value: stream } = await guard(childWait.readWithTimeout(bidi, 30000, "child pull"), 10_000, "server accept bidi " + s);
				work.push((async () => {
					let id;
					const got = await drain(stream.readable, (i, byte) => {
						if (i === 0) {
							id = identities.get(byte);
							if (id === undefined) throw new Error("duplicate or unknown stream identity " + byte);
							identities.delete(byte);
						}
						return pattern(id, i);
					});
					const w = stream.writable.getWriter();
					for (let sent = 0; sent < TOTAL; sent += CHUNK) {
						await guard(w.write(new Uint8Array(CHUNK).fill(pattern(id, sent / CHUNK))), 10_000, "server echo write");
					}
					await guard(w.close(), 10_000, "server echo close");
					return got;
				})());
			}
			const { value: recv } = await guard(childWait.readWithTimeout(uni, 30000, "child pull"), 10_000, "server accept uni");
			const uniGot = await drain(recv, i => pattern(99, i));
			resolveServer({ bidi: await guard(Promise.all(work), 30_000, "server bidi drains"), uni: uniGot });
		},
	});

	const wt = new WebTransport("https://127.0.0.1:" + server.address.port, {
		tls: { insecureSkipVerify: true },
	});
	await guard(wt.ready, 10_000, "client ready");
	const echoes = [];
	for (let s = 0; s < STREAMS; s++) {
		const { readable, writable } = await guard(wt.createBidirectionalStream(), 10_000, "client open bidi " + s);
		const w = writable.getWriter();
		(async () => {
			for (let sent = 0; sent < TOTAL; sent += CHUNK) {
				const v = new Uint8Array(CHUNK);
				for (let i = 0; i < CHUNK; i++) v[i] = pattern(s, sent + i);
				await guard(w.write(v), 10_000, "client write " + s);
			}
			await guard(w.close(), 10_000, "client close " + s);
		})();
		// The first client stream uses BYOB with unaligned read boundaries.
        echoes.push(drain(readable, i => pattern(s, Math.floor(i / CHUNK)), s === 0));
    }
    const uw = (await guard(wt.createUnidirectionalStream(), 10_000, "client open uni")).getWriter();
	for (let sent = 0; sent < TOTAL; sent += CHUNK) {
		const v = new Uint8Array(CHUNK);
		for (let i = 0; i < CHUNK; i++) v[i] = pattern(99, sent + i);
		await guard(uw.write(v), 10_000, "client uni write");
	}
	await guard(uw.close(), 10_000, "client uni close");
	const got = await guard(serverDone, 30_000, "server done");
	const echo = await guard(Promise.all(echoes), 30_000, "client echoes");
	report({
		cfg: __TESTING__.readGroupConfigForTests(),
		group: __TESTING__.readGroupDiagnosticsSnapshotForTests(),
		state: __TESTING__.readGroupStateSnapshotForTests(),
		bidiOk: got.bidi.map(n => n === TOTAL),
		uniOk: got.uni === TOTAL,
		echo,
		handles: __TESTING__.nativeStreamHandlesSnapshotForTests(),
	});
	wt.close();
	server.close();
	process.exit(0);
`;

describe("real transfers (fixes A and B)", () => {
	for (const arm of [
		{
			name: "direct (read group off)",
			env: {
				WEBTRANSPORT_STREAM_READ_GROUP: "0",
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
			},
		},
		{
			name: "read group (default, knob unset)",
			env: {
				WEBTRANSPORT_STREAM_READ_GROUP: undefined,
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
			},
		},
		{
			name: "read group",
			env: {
				WEBTRANSPORT_STREAM_READ_GROUP: "1",
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
			},
		},
		{
			name: "read group, batch knob on",
			env: {
				WEBTRANSPORT_STREAM_READ_GROUP: "1",
				WEBTRANSPORT_STREAM_BATCH_BYTES: "65536",
			},
		},
	]) {
		it(`delivers every stream's bytes intact (${arm.name})`, async () => {
			const res = childResult(
				await runChild(transferBody, {
					...arm.env,
				}),
			) as {
				cfg: { enabled: boolean; active: boolean };
				group: {
					crossings: number;
					entries: number;
					dataEntries: number;
					maxEntriesPerCrossing: number;
				};
				state: { directFallbacks: number };
				bidiOk: boolean[];
				uniOk: boolean;
				echo: number[];
			};
			const grouped = !arm.name.startsWith("direct");
			expect(res.cfg).toEqual({ enabled: grouped, active: grouped });
			if (grouped) {
				// The bytes really rode the group: crossings carried entries and
				// no readable fell back to the direct pull. (That one crossing
				// carries several streams is pinned deterministically by the
				// "one crossing for many streams" test below.)
				expect(res.group.crossings).toBeGreaterThan(0);
				expect(res.group.entries).toBeGreaterThan(0);
				expect(res.group.dataEntries).toBeGreaterThan(0);
				expect(res.state.directFallbacks).toBe(0);
			} else {
				expect(res.group.crossings).toBe(0);
			}
			expect(res.bidiOk).toEqual(new Array(8).fill(true));
			expect(res.uniOk).toBe(true);
			expect(res.echo).toEqual(new Array(8).fill(132_000));
		}, 120_000);
	}
});

// B4 (g11t-do r1): cancelling a client bidi stream's readable is a W3C
// half-close — STOP_SENDING for the peer's half, the writable keeps working.
// The Node adapter fix B replaced intended this (`destroyOnReadableCancel =
// false`) but its async iterator's `return()` destroyed the duplex anyway.
const halfCloseBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);
	let resolveGot;
	const got = new Promise((r) => { resolveGot = r; });
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: async (session) => {
			const r = session.incomingBidirectionalStreams.getReader();
			const { value: stream } = await guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "server accept");
			const w = stream.writable.getWriter();
			await guard(w.write(new Uint8Array([1])), 10_000, "server write");
			const rd = stream.readable.getReader();
			let n = 0, error = null;
			try {
				for (;;) { const x = await guard(childWait.readWithTimeout(rd, 30000, "child pull"), 10_000, "server read"); if (x.done) break; n += x.value.byteLength; }
			} catch (e) { error = String(e); }
			resolveGot({ n, error });
		},
	});
	const wt = new WebTransport("https://127.0.0.1:" + server.address.port, { tls: { insecureSkipVerify: true } });
	await guard(wt.ready, 10_000, "client ready");
	const { readable, writable } = await guard(wt.createBidirectionalStream(), 10_000, "client open");
	const w = writable.getWriter();
	await guard(w.write(new Uint8Array(10)), 10_000, "client write 10");
	const rr = readable.getReader();
	await guard(childWait.readWithTimeout(rr, 30000, "child pull"), 10_000, "client read");
	await guard(rr.cancel("done reading"), 10_000, "client cancel");
	await Bun.sleep(100);
	let writeError = null;
	try {
		await guard(w.write(new Uint8Array(20)), 10_000, "client write 20");
		await guard(w.close(), 10_000, "client close");
	} catch (e) { writeError = String(e); }
	const server_ = await Promise.race([got, Bun.sleep(5000).then(() => ({ n: -1, error: "timeout" }))]);
	report({ writeError, server: server_ });
	wt.close();
	server.close();
	process.exit(0);
`;

describe("client bidi readable cancel (fix B, B4)", () => {
	it("stops only the receive half: the writable still delivers and FINs", async () => {
		const res = childResult(await runChild(halfCloseBody, {})) as {
			writeError: string | null;
			server: { n: number; error: string | null };
		};
		expect(res.writeError).toBeNull();
		expect(res.server).toEqual({ n: 30, error: null });
	}, 60_000);
});

// A-B1 / C-B2: group delivery reads at most one chunk ahead of a stalled
// consumer. Many streams each answer one read and then stall while the peer
// keeps sending far more than the configured session and global caps. Beyond
// that one chunk per stream, which waits in the readable's queue still
// charged to the native budgets, bytes the consumers have not asked for stay
// in the transport, under the same budgets. C-B1: streams that
// were attached and never read are released from the pump when the session
// closes, and every native feeder ends.
const stalledBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);
	const { __TESTING__ } = await import(INTERNAL_MODULE);
	// One entry per crossing: every teardown crosses the drain boundary.
	if (process.env.WT_MAX_ENTRIES) __TESTING__.setReadGroupMaxEntriesForTests(Number(process.env.WT_MAX_ENTRIES));
	const STREAMS = 16;
	const UNREAD = 4;
	const PER_STREAM = 256 * 1024;
	const PER_SESSION_CAP = 64 * 1024;
	const GLOBAL_CAP = 128 * 1024;
	const limits = {
		maxQueuedBytesGlobal: GLOBAL_CAP,
		maxQueuedBytesPerSession: PER_SESSION_CAP,
		maxQueuedBytesPerStream: 16 * 1024,
	};
	const consumed = [];
	let session;
	let resolveReady;
	const ready = new Promise((r) => { resolveReady = r; });
	__TESTING__.resetReadGroupDiagnosticsForTests();
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		limits,
		onSession: async (s) => {
			session = s;
			const uni = s.incomingUnidirectionalStreams.getReader();
			for (let i = 0; i < STREAMS + UNREAD; i++) {
				const { value: readable } = await guard(childWait.readWithTimeout(uni, 30000, "child pull"), 10_000, "server accept " + i);
				// The last UNREAD streams are accepted and never read.
				if (i >= STREAMS) continue;
				const r = readable.getReader();
				const { value } = await guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "server first read " + i);
				consumed.push(value.byteLength);
				// ...and then this consumer stalls.
			}
			resolveReady();
		},
	});
	const wt = new WebTransport("https://127.0.0.1:" + server.address.port, {
		tls: { insecureSkipVerify: true },
	});
	await guard(wt.ready, 10_000, "client ready");
	// Open every stream with a small first write (well inside the connection
	// window, which the stalled streams fill later), then flood them once the
	// server has read each one once.
	const writers = [];
	for (let i = 0; i < STREAMS + UNREAD; i++) {
		const w = (await guard(wt.createUnidirectionalStream(), 10_000, "client open " + i)).getWriter();
		await guard(w.write(new Uint8Array(100).fill(i)), 10_000, "client first write " + i);
		writers.push(w);
	}
	await guard(ready, 20_000, "server read each stream once");
	// With every reader stalled, each further enqueue is a held chunk.
	// Observe controllers separately so spare capacity on one stream cannot
	// hide a second chunk on another. This child runs only this workload.
	const heldByController = new Map();
	const prototype = ReadableByteStreamController.prototype;
	const enqueue = prototype.enqueue;
	prototype.enqueue = function (chunk) {
		const bytes = chunk.byteLength;
		const result = enqueue.call(this, chunk);
		const held = heldByController.get(this) ?? [];
		held.push(bytes);
		heldByController.set(this, held);
		return result;
	};
	writers.forEach((w, i) => {
		// These park on flow control once the windows fill: never awaited,
		// and their failure at close is expected.
		void (async () => {
			try {
				for (let sent = 0; sent < PER_STREAM; sent += 4096) await w.write(new Uint8Array(4096).fill(i));
			} catch {}
		})();
	});
	// Give the transport every chance to push more than the caps.
	await Bun.sleep(750);
	const diag = __TESTING__.readGroupDiagnosticsSnapshotForTests();
	prototype.enqueue = enqueue;
	const stalled = {
		chunks: Array.from(heldByController.values()),
		state: __TESTING__.readGroupStateSnapshotForTests(),
		groupBytes: diag.bytes,
		consumedBytes: consumed.reduce((a, b) => a + b, 0),
		queuedGlobal: server.metricsSnapshot().queuedBytesGlobal,
		queuedSession: session.metricsSnapshot?.().queuedBytes ?? 0,
	};
	// The server ends the session: its streams are disposed, read or not.
	session.close();
	await guard(session.closed.catch(() => undefined), 10_000, "server session closed");
	let after = __TESTING__.readGroupStateSnapshotForTests();
	// The pump keeps draining what is still queued after the last stream
	// detaches, one entry per crossing here: wait for the queue too.
	const unsettled = (s) => Object.values(s).some((n) => n > 0);
	for (let i = 0; i < 100 && unsettled(after); i++) {
		await Bun.sleep(20);
		after = __TESTING__.readGroupStateSnapshotForTests();
	}
	const queuedGlobalAfter = server.metricsSnapshot().queuedBytesGlobal;
	report({ stalled, after, queuedGlobalAfter, caps: { PER_SESSION_CAP, GLOBAL_CAP }, sent: (STREAMS + UNREAD) * PER_STREAM });
	wt.close();
	server.close();
	process.exit(0);
`;

describe("read group under stalled consumers (A-B1, C-B1)", () => {
	it("holds at most one charged chunk per stream beyond what each consumer asked for, within the caps, and releases every stream at session close", async () => {
		const res = childResult(
			await runChild(stalledBody, {
				WEBTRANSPORT_STREAM_READ_GROUP: undefined,
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
				WT_MAX_ENTRIES: "1",
			}),
		) as {
			stalled: {
				chunks: number[][];
				state: { attached: number; feeding: number; heldBytes: number };
				groupBytes: number;
				consumedBytes: number;
				queuedGlobal: number;
				queuedSession: number;
			};
			after: Record<string, number>;
			queuedGlobalAfter: number;
			caps: { PER_SESSION_CAP: number; GLOBAL_CAP: number };
		};
		const { stalled, after, caps } = res;
		// Every stream is attached (read or not); the read ones are feeding.
		expect(stalled.state.attached).toBe(20);
		// What crossed into JavaScript is what the consumers took plus what
		// waits in the byte-stream queues: at most one direct-read chunk
		// (4 KiB) per stalled stream.
		expect(stalled.groupBytes).toBe(
			stalled.consumedBytes + stalled.state.heldBytes,
		);
		expect(stalled.chunks.flat().reduce((a, b) => a + b, 0)).toBe(
			stalled.state.heldBytes,
		);
		for (const held of stalled.chunks) {
			expect(held).toHaveLength(1);
			expect(held[0]).toBeLessThanOrEqual(4096);
		}
		expect(stalled.state.heldBytes).toBeGreaterThan(0);
		expect(stalled.state.heldBytes).toBeLessThanOrEqual(16 * 4096);
		// Those queued chunks are still charged to the session and global
		// receive budgets, and the budgets stay within their caps.
		expect(stalled.queuedSession).toBeGreaterThanOrEqual(
			stalled.state.heldBytes,
		);
		expect(stalled.queuedGlobal).toBeGreaterThanOrEqual(
			stalled.state.heldBytes,
		);
		expect(stalled.queuedSession).toBeLessThanOrEqual(caps.PER_SESSION_CAP);
		expect(stalled.queuedGlobal).toBeLessThanOrEqual(caps.GLOBAL_CAP);
		// Session close discards them and releases their charge.
		expect(res.queuedGlobalAfter).toBe(0);
		// Session close releases every attached stream, read or never read,
		// and every native feeder ends.
		expect(after).toEqual({
			attached: 0,
			feeding: 0,
			heldBytes: 0,
			nativeQueued: 0,
			nativeQueuedBytes: 0,
			nativeLiveKeys: 0,
			directFallbacks: 0,
		});
	}, 60_000);
});

// r2 A-B1: cancel the sole active group-fed readable while its read is in
// flight and the peer keeps sending, over and over, then leave the server
// idle. The pump stops with every cancel (it was the last stream); whatever
// read won the race with the abort must not stay in the native group's queue
// or hold receive budget. Run with chunk batching off and on.
const raceBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);
	const { __TESTING__ } = await import(INTERNAL_MODULE);
	// One entry per crossing: every teardown crosses the drain boundary.
	if (process.env.WT_MAX_ENTRIES) __TESTING__.setReadGroupMaxEntriesForTests(Number(process.env.WT_MAX_ENTRIES));
	const ROUNDS = 60;
	const leftovers = [];
	// The client opens round i's stream only when the server is ready for it,
	// so no stream waits unread long enough for its sender to time out.
	const starts = Array.from({ length: ROUNDS }, () => Promise.withResolvers());
	let resolveDone;
	const done = new Promise((r) => { resolveDone = r; });
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: async (s) => {
			try {
			const uni = s.incomingUnidirectionalStreams.getReader();
			for (let i = 0; i < ROUNDS; i++) {
				starts[i].resolve();
				const { value: readable } = await guard(childWait.readWithTimeout(uni, 30000, "child pull"), 10_000, "server accept " + i);
				const r = readable.getReader();
				await guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "server first read " + i);
				// A read is in flight natively while data keeps arriving...
				const pending = childWait.readWithTimeout(r, 30000, "child pull");
				await Bun.sleep(i % 3);
				// ...and the stream is cancelled under it.
				await guard(r.cancel("race"), 10_000, "server cancel " + i);
				await guard(pending, 10_000, "server pending read " + i);
				// The pump has stopped (this was its only stream): nothing of
				// this stream may be left in the native queue.
				await Bun.sleep(2);
				const q = __TESTING__.readGroupStateSnapshotForTests();
				if (q.nativeQueued > 0) leftovers.push({ round: i, ...q });
			}
			resolveDone(null);
			} catch (e) {
				resolveDone(String(e));
			}
		},
	});
	const wt = new WebTransport("https://127.0.0.1:" + server.address.port, {
		tls: { insecureSkipVerify: true },
	});
	await guard(wt.ready, 10_000, "client ready");
	for (let i = 0; i < ROUNDS; i++) {
		await guard(starts[i].promise, 10_000, "server ready for round " + i);
		const w = (await guard(wt.createUnidirectionalStream(), 10_000, "client open " + i)).getWriter();
		void (async () => {
			try {
				for (let n = 0; n < 512; n++) await w.write(new Uint8Array(1400).fill(i));
			} catch {}
		})();
	}
	const serverError = await guard(done, 30_000, "server rounds");
	const settled = () => {
		const s = __TESTING__.readGroupStateSnapshotForTests();
		return { ...s, queuedGlobal: server.metricsSnapshot().queuedBytesGlobal };
	};
	let state = settled();
	for (let i = 0; i < 100; i++) {
		if (state.nativeQueued === 0 && state.nativeLiveKeys === 0 && state.feeding === 0 && state.queuedGlobal === 0) break;
		await Bun.sleep(20);
		state = settled();
	}
	report({ serverError, state, leftovers });
	wt.close();
	server.close();
	process.exit(0);
`;

describe("read group teardown race (r2 A-B1)", () => {
	for (const arm of [
		{ name: "batching off", batch: undefined, maxEntries: undefined },
		{ name: "batching on", batch: "65536", maxEntries: undefined },
		{
			name: "batching on, one entry per crossing",
			batch: "65536",
			maxEntries: "1",
		},
	]) {
		it(`leaves no queued entry, live key or reserved byte behind (${arm.name})`, async () => {
			const res = childResult(
				await runChild(raceBody, {
					WEBTRANSPORT_STREAM_READ_GROUP: undefined,
					WEBTRANSPORT_STREAM_BATCH_BYTES: arm.batch,
					WT_MAX_ENTRIES: arm.maxEntries,
				}),
			) as {
				serverError: string | null;
				state: Record<string, number>;
				leftovers: unknown[];
			};
			expect(res.serverError).toBeNull();
			expect(res.leftovers).toEqual([]);
			expect(res.state).toEqual({
				attached: 0,
				feeding: 0,
				heldBytes: 0,
				nativeQueued: 0,
				nativeQueuedBytes: 0,
				nativeLiveKeys: 0,
				directFallbacks: 0,
				queuedGlobal: 0,
			});
		}, 60_000);
	}
});

// N-1 (r4): the point of the group, pinned without relying on network
// timing. Every stream has a read waiting (its feeder parked in a native
// read); the peer's bytes for all of them are sent; then the JS thread is
// blocked synchronously, so every feeder completes and queues while the
// pump's next() cannot resolve. When the thread is released, one crossing
// carries every stream's entry.
const oneCrossingBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);
	const { __TESTING__ } = await import(INTERNAL_MODULE);
	const STREAMS = 6;
	const accepted = Promise.withResolvers();
	const readers = [];
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: async (s) => {
			const uni = s.incomingUnidirectionalStreams.getReader();
			for (let i = 0; i < STREAMS; i++) {
				const { value: readable } = await guard(childWait.readWithTimeout(uni, 30000, "child pull"), 10_000, "server accept " + i);
				readers.push(readable.getReader());
			}
			accepted.resolve();
		},
	});
	const wt = new WebTransport("https://127.0.0.1:" + server.address.port, {
		tls: { insecureSkipVerify: true },
	});
	await guard(wt.ready, 10_000, "client ready");
	// Reverse the header IDs so the test cannot rely on accept position.
	const ids = Array.from({ length: STREAMS }, (_, i) => STREAMS - 1 - i);
	const writers = [];
	for (let i = 0; i < STREAMS; i++) {
		const w = (await guard(wt.createUnidirectionalStream(), 10_000, "client open " + i)).getWriter();
		// A one-byte header so the server can accept the stream.
		await guard(w.write(new Uint8Array([ids[i]])), 10_000, "client header " + i);
		writers.push(w);
	}
	await guard(accepted.promise, 10_000, "server accepted all");
	// Drain each header so every feeder is started and parked.
	// Match payloads to their own reader's header, never to accept order.
	const headers = [];
	for (const [i, r] of readers.entries()) {
		const header = await guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "header read " + i);
		if (header.done || header.value.byteLength !== 1) throw new Error("invalid header on reader " + i);
		headers.push(header.value[0]);
	}
	// Every stream now has a read waiting on an empty queue.
	const pending = readers.map((r, i) => guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "payload read " + i));
	await Bun.sleep(20);
	__TESTING__.resetReadGroupDiagnosticsForTests();
	// Issue every payload write at once and let the microtasks hand them to
	// the addon — no macrotask (and so no pump resolution) runs in between.
	const writes = writers.map((w, i) => guard(w.write(new Uint8Array(1000).fill(ids[i])), 10_000, "client payload " + i));
	for (let k = 0; k < 50; k++) await null;
	// Block the JS thread: the native side sends and receives, every feeder
	// reads and queues, and the pump's next() resolution waits for the thread.
	// Poll the group's synchronous queue count in short slices until every
	// stream's entry is queued, with a labelled deadline.
	const slice = new Int32Array(new SharedArrayBuffer(4));
	const deadline = performance.now() + 15_000;
	while (__TESTING__.readGroupStateSnapshotForTests().nativeQueued < STREAMS) {
		if (performance.now() > deadline)
			throw new Error("timed out after 15000 ms: all " + STREAMS + " entries queued while the JS thread was blocked (queued " + __TESTING__.readGroupStateSnapshotForTests().nativeQueued + ")");
		Atomics.wait(slice, 0, 0, 5);
	}
	await guard(Promise.all(writes), 10_000, "client payload writes");
	const values = await guard(Promise.all(pending), 10_000, "payload reads");
	report({
		lengths: values.map((v) => v.value?.byteLength ?? -1),
		headers,
		intact: values.every((v, i) => !v.done && v.value.every(byte => byte === headers[i])),
		group: __TESTING__.readGroupDiagnosticsSnapshotForTests(),
	});
	wt.close();
	server.close();
	process.exit(0);
`;

describe("one crossing for many streams (r4 N-1)", () => {
	it("delivers every stream completed while the thread was busy in a single crossing", async () => {
		const res = childResult(
			await runChild(oneCrossingBody, {
				WEBTRANSPORT_STREAM_READ_GROUP: undefined,
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
			}),
		) as {
			lengths: number[];
			headers: number[];
			intact: boolean;
			group: { crossings: number; maxEntriesPerCrossing: number };
		};
		expect(res.lengths).toEqual(new Array(6).fill(1000));
		expect([...res.headers].sort((a, b) => a - b)).toEqual([0, 1, 2, 3, 4, 5]);
		expect(res.intact).toBe(true);
		expect(res.group.crossings).toBe(1);
		expect(res.group.maxEntriesPerCrossing).toBe(6);
	}, 60_000);
});

// The direct pull (read group off) reads one chunk ahead of a stalled reader
// too: that chunk waits in the readable's queue still charged to the session
// and global receive budgets, and a cancel, or the session ending, releases
// the charge.
const directHoldBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});${guardSrc}
	const { createServer, WebTransport } = await import(PUBLIC_MODULE);

	const sessions = [];
	const accepted = [];
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: async (s) => {
			sessions.push(s);
			const uni = s.incomingUnidirectionalStreams.getReader();
			for (;;) {
				const next = await guard(childWait.readWithTimeout(uni, 30000, "child pull"), 10_000, "server accept").catch(() => ({ done: true }));
				if (next.done) return;
				accepted.push(next.value);
			}
		},
	});
	const settle = async (label, cond) => {
		for (let i = 0; i < 100 && !cond(); i++) await Bun.sleep(10);
		if (!cond()) throw new Error("accounting deadline: " + label);
	};
	const queued = () => server.metricsSnapshot().queuedBytesGlobal;
	const out = {};
	for (const end of ["cancel", "session close"]) {
		const wt = new WebTransport("https://127.0.0.1:" + server.address.port, { tls: { insecureSkipVerify: true } });
		await guard(wt.ready, 10_000, "client ready");
		const w = (await guard(wt.createUnidirectionalStream(), 10_000, "client open")).getWriter();
		await guard(w.write(new Uint8Array(100).fill(1)), 10_000, "first write");
		await settle("accepted", () => accepted.length > 0);
		const r = accepted.shift().getReader();
		const first = await guard(childWait.readWithTimeout(r, 30000, "child pull"), 10_000, "first read");
		// Delivery can precede the next native pull releasing the first
		// charge. Establish an empty baseline before the second write.
		const session = sessions.at(-1);
		const sessionBytes = () => session.metricsSnapshot().queuedBytes;
		await settle("first release", () => queued() === 0 && sessionBytes() === 0);
		await guard(w.write(new Uint8Array(300).fill(2)), 10_000, "second write");
		await settle("charged", () => queued() > 0 && sessionBytes() > 0);
		const held = queued();
		const sessionHeld = sessionBytes();
		if (end === "cancel") await guard(r.cancel("stop"), 10_000, "cancel");
		else {
			session.close();
			await guard(session.closed.catch(() => undefined), 10_000, "session closed");
		}
		await settle("released", () => queued() === 0 && sessionBytes() === 0);
		out[end] = { first: first.value.byteLength, held, sessionHeld, after: queued() };
		wt.close();
	}
	report(out);
	server.close();
	process.exit(0);
`;

describe("direct readable read-ahead accounting", () => {
	it("keeps the chunk read ahead charged to the budgets until a cancel or the session end releases it", async () => {
		const res = childResult(
			await runChild(directHoldBody, {
				WEBTRANSPORT_STREAM_READ_GROUP: "0",
				WEBTRANSPORT_STREAM_BATCH_BYTES: undefined,
			}),
		);
		const charged = { first: 100, held: 300, sessionHeld: 300, after: 0 };
		expect(res).toEqual({ cancel: charged, "session close": charged });
	}, 60_000);
});
