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
import { WebTransportError } from "../../src/index.js";
import { readBytes } from "../helpers/engine-parity-rig.js";
import { readWithTimeout, waitFor, withTimeout } from "../helpers/harness.js";
import {
	type Engine,
	type Loose,
	openClient,
	settle,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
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
							await waitFor(
								() => rig.sessions.length,
								(n) => n === 1,
								WAIT_MS,
								5,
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
							if (typeof stream !== "object" || stream === null)
								throw new Error("missing stream wrapper");
							const held = new WeakSet([stream]);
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
							expect(
								refused,
								"invalid chunk must reject with TypeError",
							).toBeInstanceOf(TypeError);
							expect(
								await settle(writer.closed, WAIT_MS),
								"writer must surface the original refusal",
							).toBe(refused);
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
								expect(
									session.metricsSnapshot().streamsActive,
									"held slot stays active",
								).toBe(1);
							}

							const abort = await withTimeout(
								writer.abort(9),
								WAIT_MS,
								"abort",
							);
							expect(
								abort,
								"abort of an errored writer resolves undefined",
							).toBeUndefined();
							const afterAbort = await settle(next, PENDING_MS);

							peer.close();
							const afterClose = await settle(next, WAIT_MS);
							expect(
								afterClose,
								"peer must see a typed session error",
							).toBeInstanceOf(WebTransportError);
							expect(afterClose).toMatchObject({
								source: "session",
								streamErrorCode: null,
							});

							expect({
								first,
								refused: (refused as Loose)?.name,
								afterGc: readOutcome(afterGc),
								abandoned: counted,
								abort,
								afterAbort: readOutcome(afterAbort),
								afterClose: readOutcome(afterClose),
							}).toEqual({
								first: [1, 2, 3],
								refused: "TypeError",
								afterGc: "pending",
								// Both portable server adapters omit native-only counters.
								abandoned:
									opener === "client" && client === "native" ? 0 : undefined,
								abort: undefined,
								afterAbort: "pending",
								afterClose: "E_SESSION_CLOSED",
							});
							expect(stream).toBeDefined();
							expect(held.has(stream), "retain the original wrapper").toBe(
								true,
							);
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
});
