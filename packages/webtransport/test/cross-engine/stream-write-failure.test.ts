/**
 * A failed stream write ends the stream by reset (docs/SPEC.md, "A failed
 * write ends the stream"), the same on every client × server pair, for W3C
 * writers on streams the client and the server opened, bidi and uni.
 *
 * - A write that times out (E_BACKPRESSURE_TIMEOUT) resets the send half with
 *   code 0: the peer, which never read, then reads at most the bytes the
 *   writer had sent (native's reader gets none, the reset discards them;
 *   wasm's gets what it had already taken in) and fails with
 *   E_STREAM_RESET, code 0. The uni stream leaves both sides' streamsActive.
 * - A write after the peer's STOP_SENDING fails with E_STOP_SENDING and the
 *   peer's code, and the send half is reset with that code, which frees the
 *   peer's QUIC stream credit: more stopped streams than the peer's QUIC
 *   stream limit open one after another.
 *
 * Until 1.0.0 the wasm writer left the stream open in both cases: the peer's
 * read hung after the delivered bytes, both sides held the slot until the
 * session ended, and a stopped stream kept the peer's QUIC credit.
 */
import { describe, expect, test } from "bun:test";
import { withTimeout } from "../helpers/harness.js";
import type { Engine, Loose } from "../helpers/session-end-writers.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";
import {
	acceptFirst,
	activeStreams,
	drain,
	failure,
	outcome,
	type Pair,
	runCleanups,
	startPair,
	WAIT_MS,
} from "../helpers/write-failure-rig.js";

const ENGINES: Engine[] = ["native", "wasm"];
const WRITERS = ["client", "server"] as const;
type Writer = (typeof WRITERS)[number];
const CHUNK = 64 * 1024;
const WRITE_TIMEOUT_MS = 500;
// Above the QUIC stream limit each engine gives a peer for the default
// maxStreamsPerSessionUni (200 + 16 on native).
const STOPPED_STREAMS = 230;

const sides = (pair: Pair, writer: Writer) =>
	writer === "client"
		? {
				opener: pair.client,
				peer: pair.session,
				mine: () => pair.clientRoot.metricsSnapshot(),
				theirs: () => pair.session.metricsSnapshot(),
			}
		: {
				opener: pair.session,
				peer: pair.client,
				mine: () => pair.session.metricsSnapshot(),
				theirs: () => pair.clientRoot.metricsSnapshot(),
			};

/** Open a stream of `kind` on the writer's side, write one byte, and let the peer accept it. */
async function openStream(pair: Pair, writer: Writer, kind: "bidi" | "uni") {
	const { opener, peer } = sides(pair, writer);
	const opened: Loose = await withTimeout(
		kind === "bidi"
			? opener.createBidirectionalStream()
			: opener.createUnidirectionalStream(),
		WAIT_MS,
		`open ${kind}`,
	);
	const w = (kind === "bidi" ? opened.writable : opened).getWriter();
	w.closed.catch(() => {});
	await withTimeout(w.write(Uint8Array.of(1)), WAIT_MS, `${kind} first byte`);
	const accepted = await acceptFirst(peer, kind);
	return {
		kind,
		w,
		readable: (kind === "bidi" ? accepted.readable : accepted) as Loose,
		// Held so the collector leaves both ends' other direction alone.
		held: [opened, accepted],
	};
}

/** Write `chunk` until a write does not resolve; that write's outcome. */
async function writeUntilFailure(w: Loose, chunk: () => Uint8Array) {
	let handed = 1;
	for (let i = 0; i < 256; i++) {
		const o = await outcome(w.write(chunk()));
		if (o.error || o.pending) return { failed: o, handed };
		handed += chunk().byteLength;
		await Bun.sleep(1);
	}
	throw new Error("no write failed");
}

const pairs: { server: Engine; client: Engine; writer: Writer }[] = [];
for (const server of ENGINES)
	for (const client of ENGINES)
		for (const writer of WRITERS) pairs.push({ server, client, writer });

describe.skipIf(!wasmAvailable)(
	"a failed stream write resets the stream",
	() => {
		for (const { server, client, writer } of pairs) {
			const name = `${client} client → ${server} server, ${writer} writes`;

			test(`${name}: a write that times out resets with code 0`, async () => {
				const cleanups: (() => unknown)[] = [];
				try {
					const pair = await startPair(
						server,
						client,
						writer,
						WRITE_TIMEOUT_MS,
						cleanups,
					);
					const { mine, theirs } = sides(pair, writer);
					const streams = [
						await openStream(pair, writer, "bidi"),
						await openStream(pair, writer, "uni"),
					];
					expect(await activeStreams(mine, 2)).toBe(2);
					for (const s of streams) {
						const { failed, handed } = await writeUntilFailure(
							s.w,
							() => new Uint8Array(CHUNK),
						);
						const later = await outcome(s.w.write(Uint8Array.of(2)));
						const peerRead = await drain(s.readable);
						// The write that timed out may have handed over part of its chunk.
						const sent = handed + CHUNK;
						expect({
							kind: s.kind,
							failed: failure(failed),
							later: failure(later),
							peerEnd: peerRead.end,
							peerBytesWithinSent: peerRead.bytes <= sent,
						}).toEqual({
							kind: s.kind,
							failed: { code: "E_BACKPRESSURE_TIMEOUT", sec: null },
							later: { code: "E_BACKPRESSURE_TIMEOUT", sec: null },
							peerEnd: { code: "E_STREAM_RESET", sec: 0 },
							peerBytesWithinSent: true,
						});
					}
					// The bidi stream's other direction is still open on both sides.
					expect(await activeStreams(mine, 1)).toBe(1);
					expect(await activeStreams(theirs, 1)).toBe(1);
					const held = streams.flatMap((s) => s.held);
					expect(new Set(held).size).toBe(4);
					expect(streams.map((s) => s.kind)).toEqual(["bidi", "uni"]);
				} finally {
					await runCleanups(cleanups);
				}
			}, 30_000);

			test(`${name}: a write after STOP_SENDING fails with the peer's code`, async () => {
				const cleanups: (() => unknown)[] = [];
				try {
					const pair = await startPair(server, client, writer, 1000, cleanups);
					const { mine } = sides(pair, writer);
					const streams = [
						await openStream(pair, writer, "bidi"),
						await openStream(pair, writer, "uni"),
					];
					for (const s of streams) {
						await withTimeout(s.readable.cancel(7), WAIT_MS, "peer stops");
						const { failed } = await writeUntilFailure(s.w, () =>
							Uint8Array.of(3),
						);
						const later = await outcome(s.w.write(Uint8Array.of(4)));
						expect({
							kind: s.kind,
							failed: failure(failed),
							later: failure(later),
						}).toEqual({
							kind: s.kind,
							failed: { code: "E_STOP_SENDING", sec: 7 },
							later: { code: "E_STOP_SENDING", sec: 7 },
						});
					}
					expect(await activeStreams(mine, 1)).toBe(1);
					const held = streams.flatMap((s) => s.held);
					expect(new Set(held).size).toBe(4);
					expect(streams.map((s) => s.kind)).toEqual(["bidi", "uni"]);
				} finally {
					await runCleanups(cleanups);
				}
			}, 30_000);

			test(`${name}: stopped uni streams give the peer's stream credit back`, async () => {
				const cleanups: (() => unknown)[] = [];
				try {
					const pair = await startPair(server, client, writer, 1000, cleanups);
					const { mine } = sides(pair, writer);
					let opened = 0;
					for (; opened < STOPPED_STREAMS; opened++) {
						const s = await openStream(pair, writer, "uni");
						await withTimeout(s.readable.cancel(7), WAIT_MS, "peer stops");
						const { failed } = await writeUntilFailure(s.w, () =>
							Uint8Array.of(3),
						);
						expect(failure(failed)).toEqual({ code: "E_STOP_SENDING", sec: 7 });
					}
					expect(opened).toBe(STOPPED_STREAMS);
					expect(await activeStreams(mine, 0)).toBe(0);
				} finally {
					await runCleanups(cleanups);
				}
			}, 60_000);
		}
	},
);
