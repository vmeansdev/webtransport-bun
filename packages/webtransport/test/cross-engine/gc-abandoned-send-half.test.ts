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
import {
	type ClientApi,
	type Engine,
	type Loose,
	openClient,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const SIZE = 256 * 1024;
const DROPPED = 3;
const PENDING_MS = 1000;

const byteAt = (i: number) => i % 251;
const payload = () => Uint8Array.from({ length: SIZE }, (_, i) => byteAt(i));

let collected = 0;
const collector = new FinalizationRegistry(() => {
	collected++;
});

/**
 * Opens a stream on `owner`, writes `bytes` unless empty, and keeps nothing
 * of it but a note in `collector`.
 */
async function openWriteAndDrop(
	owner: Loose,
	kind: "uni" | "bidi",
	bytes: Uint8Array,
) {
	const stream =
		kind === "bidi"
			? await owner.createBidirectionalStream()
			: await owner.createUnidirectionalStream();
	collector.register(stream, kind);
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
async function readToEnd(reader: Loose): Promise<string> {
	let n = 0;
	for (;;) {
		let next: Loose;
		try {
			next = await readWithTimeout(reader, PENDING_MS, "peer read");
		} catch (error) {
			const e = error as Loose;
			return e?.code
				? `${e.code} ${e.streamErrorCode} after ${n}`
				: `pending after ${n}`;
		}
		if (next.done) return `end ${n}`;
		const chunk = next.value as Uint8Array;
		for (let i = 0; i < chunk.length; i++)
			if (chunk[i] !== byteAt(n + i)) return `byte ${n + i} differs`;
		n += chunk.length;
	}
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

async function until(check: () => boolean, what: string) {
	const deadline = Date.now() + WAIT_MS;
	while (!check()) {
		if (Date.now() > deadline) throw new Error(`timed out: ${what}`);
		Bun.gc(true);
		await Bun.sleep(25);
	}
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
				await withTimeout(
					(async () => {
						while (rig.sessions.length < 1) await Bun.sleep(5);
					})(),
					WAIT_MS,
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
				// The peer reads nothing until the collector has run. A written
				// stream counts as abandoned only once its last byte is out, so
				// the reads start on the first collection and the collector
				// keeps running while they drain, until the count shows the
				// native release.
				const bytes = written ? payload() : new Uint8Array(0);
				const readers: Loose[] = [];
				const before = collected;
				for (let i = 0; i < DROPPED; i++) {
					await openWriteAndDrop(owner, kind, bytes);
					readers.push((await acceptFirst(other, kind)).getReader());
				}
				await until(() => collected > before, "collector release");
				const reads = Promise.all(readers.map(readToEnd));
				if (metrics)
					await until(
						() => metrics().streamsAbandoned >= 1,
						"streamsAbandoned counts the release",
					);
				const ends = await reads;
				const complete = `end ${bytes.length}`;
				expect(ends).toContain(complete);
				expect(ends.filter((e) => !e.startsWith("pending after "))).toEqual(
					ends.filter((e) => e === complete),
				);
			} finally {
				for (const fn of cleanups.reverse()) {
					try {
						await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
					} catch {}
				}
			}
		}, 30_000);
	}
});
