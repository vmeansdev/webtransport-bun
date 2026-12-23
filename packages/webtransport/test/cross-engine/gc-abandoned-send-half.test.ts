/**
 * A native stream the application drops unfinished is released by the
 * garbage collector, and its send half is finished, as in 0.3.0: the peer
 * reads every byte of the writes that resolved, then a clean end of stream,
 * on a native or a wasm peer. The payload is more than the peer takes in one
 * read and the peer reads none of it before the collector runs, the case a
 * reset would lose: the peer's stack discards on a reset the bytes it has
 * received but not handed to the application. A bidi stream
 * never written ends the same way, with no bytes. Openers: the native
 * client's Node streams and W3C facade, and the native root server's Node
 * streams. Wasm has no collector release (the stream stays open until the
 * session ends), so it opens nothing here.
 */
import { describe, expect, test } from "bun:test";
import type { Writable } from "node:stream";
import { readWithTimeout, waitFor, withTimeout } from "../helpers/harness.js";
import {
	type ClientApi,
	type Engine,
	type Loose,
	openClient,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const SIZE = 256 * 1024;
const DROPPED = 3;
const PENDING_MS = 1000;

const byteAt = (i: number) => i % 251;
const payload = (index: number) =>
	Uint8Array.from({ length: SIZE }, (_, i) => byteAt(i + index));

const collector = new FinalizationRegistry<() => void>((notify) => notify());

/**
 * Opens a stream on `owner`, writes `bytes` unless empty, and keeps nothing
 * of it but a note in `collector`.
 */
async function openWriteAndDrop(
	owner: Loose,
	kind: "uni" | "bidi",
	bytes: Uint8Array,
	onCollected: () => void,
) {
	const stream =
		kind === "bidi"
			? await owner.createBidirectionalStream()
			: await owner.createUnidirectionalStream();
	collector.register(stream, onCollected);
	if (bytes.length === 0) return;
	const web =
		typeof stream.getWriter === "function"
			? stream
			: typeof stream.writable?.getWriter === "function"
				? stream.writable
				: null;
	if (web) {
		const writer = web.getWriter();
		await withTimeout(writer.write(bytes), WAIT_MS, "write");
		writer.releaseLock();
		return;
	}
	const node = stream as Writable;
	node.on("error", () => {});
	await withTimeout(
		new Promise<void>((resolve, reject) =>
			node.write(bytes, (err) => (err ? reject(err) : resolve())),
		),
		WAIT_MS,
		"write",
	);
}

/**
 * Reads to the end, checking every byte: "end <n>", "<code> <streamErrorCode>
 * after <n>", or "pending after <n>" when nothing arrives for PENDING_MS (a
 * stream the collector kept).
 */
async function readToEnd(reader: Loose, index: number): Promise<string> {
	let n = 0;
	while (n <= 256 * 1024) {
		let next: Loose;
		try {
			next = await readWithTimeout(reader, PENDING_MS, "peer read");
		} catch (error) {
			const e = error as Loose;
			if (e?.code) return `${e.code} ${e.streamErrorCode} after ${n}`;
			if (e?.message === `timeout after ${PENDING_MS}ms: peer read`)
				return `pending after ${n}`;
			throw error;
		}
		if (next.done) return `end ${n}`;
		const chunk = next.value as Uint8Array;
		for (let i = 0; i < chunk.length; i++)
			if (chunk[i] !== (n + i + index) % 251)
				throw new Error(
					`expected intact abandoned stream ${index}, byte ${n + i} differs`,
				);
		if (!chunk.length) throw new Error("empty nonterminal read");
		n += chunk.length;
	}
	throw new Error("abandoned stream exceeded payload bound");
}

async function acceptFirst(owner: Loose, kind: "uni" | "bidi") {
	const incoming =
		kind === "bidi"
			? owner.incomingBidirectionalStreams
			: owner.incomingUnidirectionalStreams;
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, `accept ${kind}`);
	reader.releaseLock();
	return kind === "bidi" ? (value as Loose).readable : value;
}

type Case = {
	opener: "client" | "server" | "portable";
	api: ClientApi;
	peer: Engine;
	kind: "uni" | "bidi";
	written: boolean;
};
const cases: Case[] = [];
for (const peer of ENGINES)
	for (const [kind, written] of [
		["uni", true],
		["bidi", true],
		["bidi", false],
	] as const) {
		cases.push({ opener: "client", api: "node", peer, kind, written });
		cases.push({ opener: "client", api: "w3c", peer, kind, written });
		cases.push({ opener: "server", api: "w3c", peer, kind, written });
		cases.push({ opener: "portable", api: "w3c", peer, kind, written });
	}

describe.skipIf(!wasmAvailable)("a native send half dropped unfinished", () => {
	for (const { opener, api, peer, kind, written } of cases) {
		const name =
			opener === "client"
				? `native ${api} client → ${peer} server`
				: opener === "portable"
					? `native /portable server → ${peer} client`
					: `native server → ${peer} client`;
		const what = written
			? `${kind}: the peer reads every written byte, then a clean end`
			: `${kind} never written: the peer reads a clean end`;
		test(`${name}, ${what}`, async () => {
			const cleanups: (() => unknown)[] = [];
			try {
				const serverEngine = opener === "client" ? peer : "native";
				// The opening native root server uses Node streams, the /portable
				// one W3C streams; a peer server takes W3C streams on both engines
				// (/portable).
				const rig = await startServer(
					serverEngine,
					cleanups,
					false,
					opener !== "server",
				);
				const client = await openClient(
					opener === "client" ? "native" : peer,
					api,
					rig.port,
					cleanups,
					false,
				);
				await waitFor(
					() => rig.sessions.length,
					(n) => n === 1,
					WAIT_MS,
					5,
					"server session",
				);
				const session = rig.sessions[0];
				const [owner, other] =
					opener === "client" ? [client.wt, session] : [session, client.wt];
				// /portable sessions do not report the native-only streamsAbandoned.
				const metrics =
					opener === "portable"
						? null
						: opener === "server"
							? () => session.metricsSnapshot()
							: api === "node"
								? () => client.wt.metricsSnapshot()
								: await client.wt
										._getSession()
										.then((root: Loose) => () => root.metricsSnapshot());

				// Several streams: the collector is conservative and can keep any
				// one of them alive for a while, so the test asks for a release
				// of at least one and checks what the peer reads on every one.
				// Wait for one of this case's wrappers before reading. The outer
				// bidi pair can be collected before its native send handle, so keep
				// collecting while the peer drains, including on /portable.
				const expectedSize = written ? 256 * 1024 : 0;
				const readers: Loose[] = [];
				const collected = Promise.withResolvers<void>();
				for (let i = 0; i < DROPPED; i++) {
					const bytes = written ? payload(i) : new Uint8Array(0);
					expect(
						bytes.byteLength,
						written
							? "exercise full abandonment payload"
							: "unwritten bidi must stay empty",
					).toBe(expectedSize);
					await withTimeout(
						openWriteAndDrop(owner, kind, bytes, collected.resolve),
						WAIT_MS,
						"open and write abandoned stream",
					);
					readers.push((await acceptFirst(other, kind)).getReader());
				}
				expect(
					new Set(readers).size,
					"three independent abandoned readers required",
				).toBe(3);
				const gc = setInterval(() => Bun.gc(true), 25);
				cleanups.push(() => clearInterval(gc));
				Bun.gc(true);
				await withTimeout(collected.promise, WAIT_MS, "collector release");
				const ends = await Promise.all(readers.map(readToEnd));
				expect(ends, "check every abandoned stream").toHaveLength(3);
				if (metrics)
					await waitFor(
						() => metrics().streamsAbandoned,
						(n) => n >= 1,
						WAIT_MS,
						25,
						"streamsAbandoned counts the release",
					);
				const complete = `end ${expectedSize}`;
				expect(ends, "at least one dropped stream must finish").toContain(
					complete,
				);
				for (const end of ends)
					expect([complete, `pending after ${expectedSize}`]).toContain(end);
			} finally {
				const failures: unknown[] = [];
				for (const fn of cleanups.reverse()) {
					try {
						await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
					} catch (error) {
						failures.push(error);
					}
				}
				if (failures.length)
					throw new AggregateError(failures, "cleanup failed");
			}
		}, 30_000);
	}
});
