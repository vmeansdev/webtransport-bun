/**
 * A stream whose writable refused a chunk (a string is not a BufferSource)
 * sent nothing for it, on every client × server pair, bidi and uni, streams
 * the client and the server opened alike. The application still holds the
 * writable, so the stream stays open even through garbage collection: the
 * peer's read stays pending and nothing counts the stream as abandoned. The
 * writable is errored, so `writer.abort()` resolves without touching the
 * stream (WHATWG), and closing the session ends it with E_SESSION_CLOSED.
 * Until 1.0.0 the native client let the collector take a held uni stream
 * here, and quinn finished it: the peer read a clean end of stream after
 * partial data.
 */
import { describe, expect, test } from "bun:test";
import {
	type Engine,
	type Loose,
	openClient,
	settle,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
import { readBytes } from "../helpers/engine-parity-rig.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const PENDING_MS = 500;

async function acceptFirst(owner: Loose, kind: "bidi" | "uni") {
	const incoming =
		kind === "bidi"
			? owner.incomingBidirectionalStreams
			: owner.incomingUnidirectionalStreams;
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, `accept ${kind}`);
	reader.releaseLock();
	return value;
}

const readableOf = (stream: Loose) =>
	typeof stream.getReader === "function" ? stream : stream.readable;
const writableOf = (stream: Loose) =>
	typeof stream.getWriter === "function" ? stream : stream.writable;

/** Settled outcome of a peer read, as the expectation spells it. */
function readOutcome(result: Loose) {
	if (result?.pending) return "pending";
	if (result?.resolved) return "done or data";
	return result?.code ?? result?.name;
}

async function collectGarbage() {
	for (let i = 0; i < 5; i++) {
		Bun.gc(true);
		await Bun.sleep(20);
	}
}

/** `streamsAbandoned` of the opener's side, where that engine counts it. */
async function abandoned(
	opener: "client" | "server",
	wt: Loose,
	session: Loose,
) {
	if (opener === "server") return session.metricsSnapshot?.().streamsAbandoned;
	const root = await wt._getSession?.();
	return root?.metricsSnapshot?.().streamsAbandoned;
}

describe.skipIf(!wasmAvailable)("a held stream that refused a chunk", () => {
	for (const server of ENGINES)
		for (const client of ENGINES)
			for (const opener of ["client", "server"] as const)
				for (const kind of ["uni", "bidi"] as const)
					test(`${client} client → ${server} server, ${opener}-opened ${kind}`, async () => {
						const cleanups: (() => unknown)[] = [];
						try {
							const rig = await startServer(server, cleanups, false, true);
							const peer = await openClient(
								client,
								"w3c",
								rig.port,
								cleanups,
								false,
							);
							const wt = peer.wt;
							await withTimeout(
								(async () => {
									while (rig.sessions.length < 1) await Bun.sleep(5);
								})(),
								WAIT_MS,
								"server session",
							);
							const session = rig.sessions[0];
							const [owner, other] =
								opener === "client" ? [wt, session] : [session, wt];
							const create =
								kind === "bidi"
									? owner.createBidirectionalStream()
									: owner.createUnidirectionalStream();
							const stream = await withTimeout(create, WAIT_MS, "create");
							const writer = writableOf(stream).getWriter();
							writer.closed.catch(() => {});
							await withTimeout(
								writer.write(Uint8Array.of(1, 2, 3)),
								WAIT_MS,
								"write",
							);
							const accepted = await acceptFirst(other, kind);
							const peerReader = readableOf(accepted).getReader();
							const first = await readBytes(peerReader, 3);

							const refused = await settle(
								writer.write("oops" as unknown as Uint8Array),
								WAIT_MS,
							);
							await collectGarbage();
							// One read across every check below; each check bounds its own wait.
							const next = readWithTimeout(
								peerReader,
								20_000,
								"peer next read",
							);
							next.catch(() => {});
							const afterGc = await settle(next, PENDING_MS);
							const counted = await abandoned(opener, wt, session);
							if (opener === "server") {
								expect(session.metricsSnapshot().streamsActive).toBe(1);
							}

							const abort = await settle(writer.abort(9), WAIT_MS);
							const afterAbort = await settle(next, PENDING_MS);

							peer.close();
							const afterClose = await settle(next, WAIT_MS);

							expect({
								first,
								refused: (refused as Loose)?.name,
								afterGc: readOutcome(afterGc),
								abandoned: counted,
								abort: readOutcome(abort),
								afterAbort: readOutcome(afterAbort),
								afterClose: readOutcome(afterClose),
							}).toEqual({
								first: [1, 2, 3],
								refused: "TypeError",
								afterGc: "pending",
								// Both portable server adapters omit native-only counters.
								abandoned:
									opener === "client" && client === "native" ? 0 : undefined,
								abort: "done or data",
								afterAbort: "pending",
								afterClose: "E_SESSION_CLOSED",
							});
							expect(stream).toBeDefined();
						} finally {
							for (const fn of cleanups.reverse()) {
								try {
									await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
								} catch {}
							}
						}
					}, 30_000);
});
