/**
 * Ending a session puts no stream-level stop or reset the peer could take for
 * the application's ahead of the close: the receiving side's streams end with
 * the session, whether the application holds them with bytes buffered and
 * unread or never accepted them. The instrument is the peer's write, blocked
 * on flow control as the session ends: a STOP_SENDING arriving before the
 * close fails it with E_STOP_SENDING, the session's end with E_SESSION_CLOSED.
 * Every engine pair, the receiver as client (Node and W3C) and as server
 * (root and `/portable`), uni and bidi, each way the receiver ends it. An
 * idle timeout is not here: a connection that timed out sends nothing.
 */
import { describe, expect, test } from "bun:test";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";
import {
	blockAll,
	type Engine,
	type Loose,
	openClient,
	settle,
	startServer,
	WAIT_MS,
	writerOf,
} from "../helpers/session-end-writers.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";
import { expectSessionEnd, finishSessionRig } from "./session-end-checks.js";

const ENGINES: Engine[] = ["native", "wasm"];

type Receiver =
	| { side: "client"; engine: Engine; api: "node" | "w3c" }
	| { side: "server"; engine: Engine; portable: boolean };
type Ending = "client close" | "session close" | "server close";

const RECEIVERS: Receiver[] = [
	{ side: "client", engine: "native", api: "node" },
	{ side: "client", engine: "native", api: "w3c" },
	{ side: "client", engine: "wasm", api: "w3c" },
	{ side: "server", engine: "native", portable: false },
	{ side: "server", engine: "native", portable: true },
	{ side: "server", engine: "wasm", portable: false },
];

function describeReceiver(r: Receiver) {
	return r.side === "client"
		? `${r.engine} ${r.api} client`
		: `${r.engine} ${r.portable ? "portable" : "root"} server`;
}

async function acceptNext(owner: Loose, kind: "uni" | "bidi") {
	const name = `incoming${kind === "bidi" ? "Bi" : "Uni"}directionalStreams`;
	const src = owner[name];
	const incoming = typeof src === "function" ? src.call(owner) : src;
	if (typeof incoming.getReader !== "function")
		return (
			await nextWithTimeout(
				incoming[Symbol.asyncIterator](),
				WAIT_MS,
				`accept ${kind}`,
			)
		).value;
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, `accept ${kind}`);
	reader.releaseLock();
	return value;
}

/**
 * Read the first byte and leave the rest unread: a W3C readable then holds
 * the chunk it read ahead, a Node stream fills its buffer. Returns what must
 * stay referenced.
 */
async function readOnceAndStop(stream: Loose): Promise<unknown> {
	const readable =
		typeof stream.getReader === "function" ? stream : stream.readable;
	if (readable && typeof readable.getReader === "function") {
		const reader = readable.getReader();
		reader.closed.catch(() => {});
		const first = await readWithTimeout(reader, WAIT_MS, "first read");
		expect(first.value, "unread stream setup byte before blocking").toEqual(
			Uint8Array.of(1),
		);
		return reader;
	}
	stream.on("error", () => {});
	stream.on("readable", () => {});
	await waitFor(
		() => stream.readableLength,
		(n) => n > 0,
		WAIT_MS,
		5,
		"node buffer",
	);
	return stream;
}

async function open(owner: Loose, kind: "uni" | "bidi") {
	const p =
		kind === "bidi"
			? owner.createBidirectionalStream()
			: owner.createUnidirectionalStream();
	return withTimeout(p, WAIT_MS, `open ${kind}`);
}

async function oneCase(
	receiver: Receiver,
	peer: Engine,
	ending: Ending,
	nativeWriterSessionBytes?: number,
) {
	const cleanups: (() => unknown)[] = [];
	try {
		const byClient = receiver.side === "client";
		const rig = await startServer(
			byClient ? peer : receiver.engine,
			cleanups,
			false,
			!byClient && receiver.portable,
			byClient ? nativeWriterSessionBytes : undefined,
		);
		const client = await openClient(
			byClient ? receiver.engine : peer,
			byClient ? receiver.api : "w3c",
			rig.port,
			cleanups,
			false,
			byClient ? undefined : nativeWriterSessionBytes,
		);
		await waitFor(
			() => rig.sessions.length,
			(n) => n > 0,
			WAIT_MS,
			5,
			"server session",
		);
		const session = rig.sessions[0];
		const [own, writerSide] = byClient
			? [client.wt, session]
			: [session, client.wt];
		const held: unknown[] = [];
		const writers = [];
		for (const kind of ["uni", "bidi"] as const) {
			// The first stream of each kind is accepted and read once; the
			// others are never accepted.
			const read = await open(writerSide, kind);
			const readWriter = writerOf(`${kind} buffered`, read);
			await withTimeout(readWriter.write(Uint8Array.of(1)), WAIT_MS, "write");
			const accepted = await acceptNext(own, kind);
			held.push(read, accepted, await readOnceAndStop(accepted));
			writers.push(readWriter);
			// An incoming readable may take the first of these into its queue,
			// so the second one is still with the engine as the session ends.
			for (const n of [1, 2]) {
				const unread = await open(writerSide, kind);
				const w = writerOf(`${kind} never accepted ${n}`, unread);
				await withTimeout(w.write(Uint8Array.of(1)), WAIT_MS, "write");
				held.push(unread);
				writers.push(w);
			}
		}
		// A 256 KiB write sometimes completed during teardown with native
		// peers in either direction. Admission and remote close can race.
		// Keep the write larger than the queue, receive window and read-ahead.
		const largeWrite =
			nativeWriterSessionBytes === undefined &&
			receiver.engine === "native" &&
			peer === "native";
		const blocked = await blockAll(
			writers,
			largeWrite ? 2 * 1024 * 1024 : undefined,
		);

		let shutdown: Promise<unknown> | undefined;
		if (ending === "client close") client.close();
		else if (ending === "session close")
			session.close({ code: 7, reason: "bye" });
		else
			shutdown = withTimeout(
				Promise.resolve(rig.srv.close()),
				WAIT_MS,
				"server close",
			);

		const [outcomes] = await Promise.all([
			Promise.all(blocked.map((p) => settle(p, WAIT_MS))),
			shutdown,
		]);
		expect(held.every((h) => h !== undefined)).toBe(true);
		return writers.map((w, i) => {
			const e = outcomes[i] as Loose;
			expectSessionEnd(e);
			const code = e?.code ?? (e?.pending ? "pending" : "resolved");
			return `${w.name}: ${code}${e?.streamErrorCode != null ? ` ${e.streamErrorCode}` : ""}`;
		});
	} finally {
		await finishSessionRig(cleanups);
	}
}

describe.skipIf(!wasmAvailable)(
	"a session ended over streams it holds unread or never accepted",
	() => {
		const expectedEnds = ["uni", "bidi"].flatMap((kind) =>
			["buffered", "never accepted 1", "never accepted 2"].map(
				(what) => `${kind} ${what}: E_SESSION_CLOSED`,
			),
		);
		test("native Node client close rejects six independent 256 KiB writes", async () => {
			// Half the session budget is available for sends. Fit all six stream
			// caps so a stopped sibling cannot free shared capacity for another write.
			const ends = await oneCase(
				{ side: "client", engine: "native", api: "node" },
				"native",
				"client close",
				4 * 1024 * 1024,
			);
			expect(ends).toEqual(expectedEnds);
		}, 60_000);
		test("native portable session close rejects six independent 256 KiB writes", async () => {
			const ends = await oneCase(
				{ side: "server", engine: "native", portable: true },
				"native",
				"session close",
				4 * 1024 * 1024,
			);
			expect(ends).toEqual(expectedEnds);
		}, 60_000);
		for (const receiver of RECEIVERS)
			for (const peer of ENGINES)
				for (const ending of (receiver.side === "client"
					? ["client close"]
					: ["session close", "server close"]) as Ending[])
					test(`${describeReceiver(receiver)}, ${peer} writer, ${ending}: the peer's blocked writes end with E_SESSION_CLOSED`, async () => {
						const ends = await oneCase(receiver, peer, ending);
						expect(ends).toEqual(expectedEnds);
					}, 60_000);
	},
);
