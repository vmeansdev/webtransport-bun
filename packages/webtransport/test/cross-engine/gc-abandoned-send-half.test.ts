/**
 * A native stream the application drops unfinished, after writing to it, is
 * released by the garbage collector, and its send half is reset with
 * application code 0: the peer reads the bytes that arrived, then its read
 * fails with E_STREAM_RESET / streamErrorCode 0, on a native or a wasm peer.
 * Until 1.0.0 quinn finished the dropped half, so the peer read a clean end
 * of stream it could not tell from a complete one. Openers: the native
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
	settle,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const BYTES = [1, 2, 3];
const DROPPED = 3;
const PENDING_MS = 1000;

/** Opens a stream on `owner`, writes BYTES, and keeps nothing of it. */
async function openWriteAndDrop(owner: Loose, kind: "uni" | "bidi") {
	const stream =
		kind === "bidi"
			? await owner.createBidirectionalStream()
			: await owner.createUnidirectionalStream();
	const web =
		typeof stream.getWriter === "function"
			? stream
			: typeof stream.writable?.getWriter === "function"
				? stream.writable
				: null;
	if (web) {
		const writer = web.getWriter();
		await withTimeout(writer.write(Uint8Array.of(...BYTES)), WAIT_MS, "write");
		writer.releaseLock();
		return;
	}
	const node = stream as Writable;
	node.on("error", () => {});
	await withTimeout(
		new Promise<void>((resolve, reject) =>
			node.write(Uint8Array.of(...BYTES), (err) =>
				err ? reject(err) : resolve(),
			),
		),
		WAIT_MS,
		"write",
	);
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

async function collectUntilAbandoned(metrics: () => Loose) {
	const deadline = Date.now() + WAIT_MS;
	while (metrics().streamsAbandoned < 1) {
		if (Date.now() > deadline) throw new Error("timed out: collector release");
		Bun.gc(true);
		await Bun.sleep(25);
	}
}

type Case = {
	opener: "client" | "server";
	api: ClientApi;
	peer: Engine;
	kind: "uni" | "bidi";
};
const cases: Case[] = [];
for (const peer of ENGINES)
	for (const kind of ["uni", "bidi"] as const) {
		cases.push({ opener: "client", api: "node", peer, kind });
		cases.push({ opener: "client", api: "w3c", peer, kind });
		cases.push({ opener: "server", api: "w3c", peer, kind });
	}

describe.skipIf(!wasmAvailable)("a native send half dropped unfinished", () => {
	for (const { opener, api, peer, kind } of cases) {
		const name =
			opener === "client"
				? `native ${api} client → ${peer} server`
				: `native server → ${peer} client`;
		test(`${name}, ${kind}: the peer reads the bytes, then a reset with code 0, never a clean end`, async () => {
			const cleanups: (() => unknown)[] = [];
			try {
				const serverEngine = opener === "server" ? "native" : peer;
				// The opening native server uses Node streams (root API); a
				// peer server takes W3C streams on both engines (/portable).
				const rig = await startServer(
					serverEngine,
					cleanups,
					false,
					opener === "client",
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
				const metrics =
					opener === "server"
						? () => session.metricsSnapshot()
						: api === "node"
							? () => client.wt.metricsSnapshot()
							: await client.wt
									._getSession()
									.then((root: Loose) => () => root.metricsSnapshot());

				// Several streams: the collector is conservative and can keep any
				// one of them alive for a while, so the test asks for a release
				// of at least one and checks what the peer reads on every one.
				const readers: Loose[] = [];
				for (let i = 0; i < DROPPED; i++) {
					await openWriteAndDrop(owner, kind);
					const reader = (await acceptFirst(other, kind)).getReader();
					const first = await readWithTimeout(reader, WAIT_MS, "peer read");
					expect(Array.from(first.value as Uint8Array)).toEqual(BYTES);
					readers.push(reader);
				}
				await collectUntilAbandoned(metrics);
				const ends: unknown[] = [];
				for (const reader of readers) {
					const end = await settle(
						readWithTimeout(reader, WAIT_MS, "peer end"),
						PENDING_MS,
					);
					ends.push(
						(end as Loose)?.pending
							? "pending"
							: (end as Loose)?.resolved
								? "end of stream"
								: `${(end as Loose)?.code} ${(end as Loose)?.streamErrorCode}`,
					);
				}
				const resets = ends.filter((e) => e === "E_STREAM_RESET 0").length;
				expect(resets).toBeGreaterThanOrEqual(1);
				expect(ends.filter((e) => e !== "pending")).toEqual(
					Array(resets).fill("E_STREAM_RESET 0"),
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
