/**
 * Closing a session sends nothing on its streams: a native side that closes
 * while it holds a stream with an unfinished send half (and, bidi, unread
 * bytes buffered) leaves the peer's pending read to end with
 * E_SESSION_CLOSED, never E_STREAM_RESET or a clean end of stream. A Node
 * `Duplex` with buffered bytes is destroyed by its session's end; its native
 * handle is released only once the connection has closed, since an
 * unfinished send half released earlier is finished on the still-open
 * connection, and its FIN could reach the peer ahead of the session's close.
 */
import { describe, expect, test } from "bun:test";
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
import { expectSessionEnd, finishSessionRig } from "./session-end-checks.js";

const ENGINES: Engine[] = ["native", "wasm"];
const ROUNDS = 4;

type Opener =
	| "native node client"
	| "native w3c client"
	| "native root server"
	| "native portable server";
const OPENERS: Opener[] = [
	"native node client",
	"native w3c client",
	"native root server",
	"native portable server",
];

async function write(stream: Loose, bytes: Uint8Array) {
	const web =
		typeof stream.getWriter === "function"
			? stream
			: typeof stream.writable?.getWriter === "function"
				? stream.writable
				: null;
	if (web) {
		const writer = web.getWriter();
		writer.closed.catch(() => {});
		await withTimeout(writer.write(bytes), WAIT_MS, "write");
		writer.releaseLock();
		return;
	}
	stream.on("error", () => {});
	await withTimeout(
		new Promise<void>((resolve, reject) =>
			stream.write(bytes, (err?: Error | null) =>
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
	return value as Loose;
}

async function oneRound(opener: Opener, peer: Engine, kind: "uni" | "bidi") {
	const cleanups: (() => unknown)[] = [];
	try {
		const byClient = opener.endsWith("client");
		const rig = await startServer(
			byClient ? peer : "native",
			cleanups,
			false,
			opener !== "native root server",
		);
		const client = await openClient(
			byClient ? "native" : peer,
			opener === "native node client" ? "node" : "w3c",
			rig.port,
			cleanups,
			false,
		);
		await waitFor(
			() => rig.sessions.length,
			(n) => n > 0,
			WAIT_MS,
			5,
			"server session",
		);
		const session = rig.sessions[0];
		const [own, other] = byClient ? [client.wt, session] : [session, client.wt];
		const stream: Loose =
			kind === "bidi"
				? await withTimeout(
						own.createBidirectionalStream(),
						WAIT_MS,
						"open bidi",
					)
				: await withTimeout(
						own.createUnidirectionalStream(),
						WAIT_MS,
						"open uni",
					);
		await write(stream, Uint8Array.of(1));
		const accepted = await acceptFirst(other, kind);
		const reader = (kind === "bidi" ? accepted.readable : accepted).getReader();
		const first = await readWithTimeout(reader, WAIT_MS, "peer first read");
		expect(first.value, "peer must receive setup byte before close").toEqual(
			Uint8Array.of(1),
		);
		if (kind === "bidi") {
			await write(accepted, new Uint8Array(100));
			// A Node reader buffers what arrives without consuming it.
			if (typeof stream.on === "function") stream.on("readable", () => {});
			await Bun.sleep(100);
		}
		const pending = readWithTimeout(reader, WAIT_MS, "peer pending read");
		if (byClient) client.close();
		else session.close();
		const end = await settle(pending, WAIT_MS);
		expect(stream).toBeDefined();
		expectSessionEnd(end);
		return (end as Loose)?.code ?? end;
	} finally {
		await finishSessionRig(cleanups);
	}
}

describe.skipIf(!wasmAvailable)(
	"a session closed over an unfinished stream",
	() => {
		for (const opener of OPENERS)
			for (const peer of ENGINES)
				for (const kind of ["bidi", "uni"] as const)
					test(`${opener} closes, ${peer} peer, ${kind}: the peer's read ends with E_SESSION_CLOSED`, async () => {
						const ends: unknown[] = [];
						for (let i = 0; i < ROUNDS; i++)
							ends.push(await oneRound(opener, peer, kind));
						expect(ends).toEqual(Array(ROUNDS).fill("E_SESSION_CLOSED"));
					}, 60_000);
	},
);
