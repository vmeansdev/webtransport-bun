/**
 * A relay pipes a stream of one session into a stream of another. When the
 * first session ends, `pipeline()` destroys the second stream with that
 * session's E_SESSION_CLOSED. The second session is still open, so its
 * stream must reset on the wire (the receive half's STOP_SENDING is covered
 * on recording handles in foreign-session-end-destroy.test.ts). Until 1.0.0 such a stream took the foreign error
 * for its own session's end, sent nothing, and the peer read a clean end of
 * stream on truncated data.
 */
import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../../src/index.js";
import { pipeline } from "node:stream";
import {
	type Loose,
	openClient,
	settle,
	startServer,
	WAIT_MS,
} from "../../helpers/session-end-writers.js";
import {
	nextWithTimeout,
	waitFor,
	readWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";

async function relayRig(cleanups: (() => unknown)[]) {
	const up = await startServer("native", cleanups, false);
	const down = await startServer("native", cleanups, false);
	const a = await openClient("native", "node", up.port, cleanups, false);
	const b = await openClient("native", "node", down.port, cleanups, false);
	await waitFor(
		() => up.sessions.length > 0 && down.sessions.length > 0,
		Boolean,
		WAIT_MS,
		5,
		"server sessions",
	);
	return { a: a.wt, b: b.wt, up: up.sessions[0], down: down.sessions[0] };
}

async function accepted(owner: Loose, kind: "Bi" | "Uni") {
	const incoming = owner[`incoming${kind}directionalStreams`];
	if (typeof incoming === "function") {
		const it = incoming.call(owner)[Symbol.asyncIterator]();
		return (await nextWithTimeout(it, WAIT_MS, `accept ${kind}`)).value;
	}
	const reader = incoming.getReader();
	const { value } = await readWithTimeout(reader, WAIT_MS, `accept ${kind}`);
	reader.releaseLock();
	return value as Loose;
}

function written(stream: Loose, bytes: Uint8Array) {
	return withTimeout(
		new Promise<void>((resolve, reject) =>
			stream.write(bytes, (err?: Error | null) =>
				err ? reject(err) : resolve(),
			),
		),
		WAIT_MS,
		"write",
	);
}

async function readPrefix(readable: ReadableStream<Uint8Array>) {
	const reader = readable.getReader();
	const bytes: number[] = [];
	while (bytes.length < 3) {
		const read = await readWithTimeout(reader, WAIT_MS, "relay prefix");
		if (read.done || !read.value.length)
			throw new Error("missing relay prefix");
		bytes.push(...read.value);
		expect(
			bytes,
			"relay setup prefix reaches receiver before upstream ends",
		).toEqual([1, 2, 3].slice(0, bytes.length));
	}
	return reader;
}
async function drain(reader: Awaited<ReturnType<typeof readPrefix>>) {
	const failure = await readWithTimeout(reader, WAIT_MS, "relayed read").then(
		() => null,
		(err) => err,
	);
	expect(
		failure,
		"downstream reset carries a typed stream error",
	).toBeInstanceOf(WebTransportError);
	return failure.code;
}
async function withRig(
	fn: (rig: Awaited<ReturnType<typeof relayRig>>) => Promise<void>,
) {
	const cleanups: (() => unknown)[] = [];
	try {
		await fn(await relayRig(cleanups));
	} finally {
		const failures: unknown[] = [];
		for (const close of cleanups.reverse()) {
			try {
				await withTimeout(Promise.resolve(close()), WAIT_MS, "cleanup");
			} catch (error) {
				failures.push(error);
			}
		}
		if (failures.length)
			throw new Error("relay cleanup must complete", {
				cause: new AggregateError(failures),
			});
	}
}

async function relayToOpenSession(kind: "Bi" | "Uni") {
	let seen = "";
	await withRig(async ({ a, b, up, down }) => {
		const source = await up.createUnidirectionalStream();
		source.on("error", () => {});
		await written(source, Uint8Array.of(1, 2, 3));
		const incoming = await accepted(a, "Uni");
		const out =
			kind === "Bi"
				? await b.createBidirectionalStream()
				: await b.createUnidirectionalStream();
		out.on("error", () => {});
		const relayed = new Promise<unknown>((resolve) =>
			pipeline(incoming, out, resolve),
		);
		const peer = await accepted(down, kind);
		const reader = await readPrefix(kind === "Bi" ? peer.readable : peer);
		up.close({ code: 9, reason: "upstream died" });
		const err = await withTimeout(relayed, WAIT_MS, "relay ends");
		// Still referenced here on purpose: a source let go of unfinished is
		// finished by the collector, and the relay then ends cleanly before
		// the close.
		expect(source.writableFinished).toBe(false);
		expect((err as { code?: string })?.code).toBe("E_SESSION_CLOSED");
		seen = await drain(reader);
		expect(await settle(b.closed, 50)).toEqual({ pending: true });
	});
	return seen;
}

describe.skipIf(!wasmAvailable)(
	"a stream destroyed with another session's E_SESSION_CLOSED",
	() => {
		for (const kind of ["Uni", "Bi"] as const)
			test(`a relayed ${kind === "Bi" ? "bidi" : "uni"} stream resets on its open session`, async () => {
				expect(await relayToOpenSession(kind)).toBe("E_STREAM_RESET");
			}, 30_000);
	},
);
