/**
 * The raw `WasmStream.writeAll` ends a stream on a failed write the way native
 * does (docs/SPEC.md, "A failed write ends the stream"), streams the client
 * and the server opened, bidi and uni: a write that times out resets the send
 * half with code 0, a write after the peer's STOP_SENDING fails with its code,
 * and later writes fail with the same error. A refused chunk and a write after
 * `finish()` put nothing on the wire. Until 1.0.0 a timed-out write left the
 * stream open: the peer's read never ended and both sides held the slot.
 * The W3C writers and the other engine are covered by
 * test/cross-engine/stream-write-failure.test.ts.
 */
import { describe, expect, test } from "bun:test";
import type { WasmSession, WasmStream } from "../../../src/wasm/api.js";
import { waitFor } from "../../helpers/harness.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";
import {
	realManagedPair,
	trackedStreamCount,
} from "../../helpers/wasm-limits-setup.js";

const WAIT_MS = 3000;
const CHUNK = 64 * 1024;

type Loose = { code?: string; streamErrorCode?: number | null; name?: string };

async function failureOf(p: Promise<unknown>) {
	const settled = await Promise.race([
		p.then(
			() => "resolved",
			(error: Loose) => ({
				code: error.code ?? error.name,
				sec: error.streamErrorCode ?? null,
			}),
		),
		Bun.sleep(WAIT_MS).then(() => "pending"),
	]);
	return settled;
}

/** Open a stream on `writer`, write one byte, and pause it on the peer. */
async function openPaused(
	writer: WasmSession,
	peer: WasmSession,
	bidi: boolean,
) {
	const accepted: WasmStream[] = [];
	peer.onIncomingStream((s) => {
		s.pause();
		accepted.push(s);
	});
	const stream = bidi
		? writer.createBidirectionalStream()
		: writer.createUnidirectionalStream();
	await stream.writeAll(Uint8Array.of(1));
	await waitFor(
		() => accepted.length,
		(n) => n === 1,
		WAIT_MS,
	);
	return { stream, peerStream: accepted[0] as WasmStream };
}

/** How the peer's stream ends once it reads again: its reset code, or "fin". */
async function peerEnd(peerStream: WasmStream) {
	let end = null as number | "fin" | null;
	peerStream.onReset((code) => {
		end = code;
	});
	peerStream.onData((_data, fin) => {
		if (fin) end = "fin";
	});
	peerStream.resume();
	try {
		await waitFor(
			() => end,
			(v) => v !== null,
			WAIT_MS,
		);
	} catch {}
	return end;
}

describe.skipIf(!wasmAvailable)("raw wasm stream write failures", () => {
	for (const writerSide of ["client", "server"] as const)
		for (const bidi of [true, false]) {
			const name = `${writerSide}-opened ${bidi ? "bidi" : "uni"}`;
			const setup = async () => {
				const pair = await realManagedPair({ backpressureTimeoutMs: 300 });
				const sides =
					writerSide === "client"
						? {
								writer: pair.clientSession,
								peer: pair.serverSession,
								manager: pair.clientManager,
							}
						: {
								writer: pair.serverSession,
								peer: pair.clientSession,
								manager: pair.serverManager,
							};
				const close = () => {
					pair.clientManager.close();
					pair.serverManager.close();
				};
				return { ...sides, close };
			};

			test(`${name}: a write that times out resets the send half with code 0`, async () => {
				const { writer, peer, manager, close } = await setup();
				try {
					const { stream, peerStream } = await openPaused(writer, peer, bidi);
					let failed: unknown = "no failure";
					for (let i = 0; i < 256 && failed === "no failure"; i++) {
						const o = await failureOf(stream.writeAll(new Uint8Array(CHUNK)));
						if (o !== "resolved") failed = o;
					}
					const later = await failureOf(stream.writeAll(Uint8Array.of(2)));
					expect({ failed, later }).toEqual({
						failed: { code: "E_BACKPRESSURE_TIMEOUT", sec: null },
						later: { code: "E_BACKPRESSURE_TIMEOUT", sec: null },
					});
					expect(await peerEnd(peerStream)).toBe(0);
					// A bidi stream's receive half is still open.
					expect(trackedStreamCount(manager)).toBe(bidi ? 1 : 0);
				} finally {
					close();
				}
			});

			test(`${name}: a write after STOP_SENDING fails with the peer's code`, async () => {
				const { writer, peer, manager, close } = await setup();
				try {
					const { stream, peerStream } = await openPaused(writer, peer, bidi);
					peerStream.stop(9);
					let failed: unknown = "no failure";
					for (let i = 0; i < 200 && failed === "no failure"; i++) {
						const o = await failureOf(stream.writeAll(Uint8Array.of(3)));
						if (o !== "resolved") failed = o;
						else await Bun.sleep(5);
					}
					const later = await failureOf(stream.writeAll(Uint8Array.of(4)));
					expect({ failed, later }).toEqual({
						failed: { code: "E_STOP_SENDING", sec: 9 },
						later: { code: "E_STOP_SENDING", sec: 9 },
					});
					expect(trackedStreamCount(manager)).toBe(bidi ? 1 : 0);
				} finally {
					close();
				}
			});

			test(`${name}: a refused chunk or a write after finish() sends no reset`, async () => {
				const { writer, peer, close } = await setup();
				try {
					const { stream, peerStream } = await openPaused(writer, peer, bidi);
					const refused = await failureOf(
						stream.writeAll("oops" as unknown as Uint8Array),
					);
					expect(refused).toEqual({ code: "TypeError", sec: null });
					stream.finish();
					const afterFinish = await failureOf(
						stream.writeAll(Uint8Array.of(5)),
					);
					expect(afterFinish).toEqual({ code: "E_STREAM_RESET", sec: null });
					expect(await peerEnd(peerStream)).toBe("fin");
				} finally {
					close();
				}
			});
		}
});
