/**
 * A native client's Node receive streams when the server finishes a stream
 * and closes the session at once: a stream being read reaches its reader
 * whole and ends cleanly; one never read, or one the server left unfinished,
 * fails with E_SESSION_CLOSED (docs/SPEC.md, "Streams at session end").
 */
import { afterAll, describe, expect, it } from "bun:test";
import type { Duplex, Readable, Writable } from "node:stream";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransportError,
} from "../../../src/index.js";
import { generateLocalhostCert } from "../../helpers/certs.js";
import {
	forEachWithTimeout,
	nextWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";

// Use the absolute offset so reordered or repeated chunks are observable.
function payloadByte(i: number) {
	return (5 + i * 31 + (i >>> 8) * 17 + (i >>> 16)) & 255;
}
const BYTES = 256 * 1024;
/** Unread, a native client uni stream holding 256 KiB gets stopped, which
 * fails the server's write before it can close the session. */
const LATE_BYTES = 16 * 1024;
const WAIT_MS = 5000;

const generated = generateLocalhostCert();
if (!generated) throw new Error("failed to generate the test certificate");
const cert = generated;
afterAll(() => cert.cleanup());

type Kind = "bidi" | "uni";
type Mode = "reading" | "late" | "unfinished";

function nodeWrite(stream: Writable, bytes: Uint8Array): Promise<void> {
	return new Promise((resolve, reject) =>
		stream.write(bytes, (err) => (err ? reject(err) : resolve())),
	);
}

/**
 * The server sends `BYTES` on a `kind` stream, then closes the session. A uni
 * stream gets one byte first, and the rest once the client signals on a bidi
 * stream: after its first read, or at once when it reads late.
 */
async function serverSendsThenCloses(kind: Kind, mode: Mode) {
	let finished = false;
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: async (session: ServerSession) => {
			const uni =
				kind === "uni" ? await session.createUnidirectionalStream() : null;
			if (uni) await nodeWrite(uni, Uint8Array.of(payloadByte(0)));
			const accepted = await readWithTimeout(
				session.incomingBidirectionalStreams.getReader(),
				WAIT_MS,
				"accept",
			);
			if (accepted.done) return;
			// Accepting the WT stream header does not mean the client has
			// received the uni stream. Wait for its application-level signal.
			const go = await readWithTimeout(
				accepted.value.readable.getReader(),
				WAIT_MS,
				"client ready",
			);
			if (go.done || go.value[0] !== 0x67) throw new Error("missing go signal");
			const total = mode === "late" ? LATE_BYTES : BYTES;
			const rest = Uint8Array.from({ length: total - (uni ? 1 : 0) }, (_, i) =>
				payloadByte(i + (uni ? 1 : 0)),
			);
			const finish = mode !== "unfinished";
			if (uni) {
				await nodeWrite(uni, rest);
				if (finish) {
					await withTimeout(
						new Promise<void>((resolve, reject) =>
							uni.end((err?: Error | null) => (err ? reject(err) : resolve())),
						),
						WAIT_MS,
						"finish uni",
					);
					finished = uni.writableFinished;
				}
			} else {
				const writer = accepted.value.writable.getWriter();
				await writer.write(rest);
				if (finish) {
					await writer.close();
					await withTimeout(writer.closed, WAIT_MS, "finish bidi");
					finished = true;
				}
			}
			session.close({ code: 4000, reason: "done" });
		},
	});
	try {
		const session = await withTimeout(
			connect(`https://127.0.0.1:${server.address.port}`, {
				tls: { insecureSkipVerify: true },
			}),
			WAIT_MS,
			"connect",
		);
		const control = await session.createBidirectionalStream();
		const signal = () => control.write(Buffer.from("go"));
		let stream: Duplex | Readable;
		if (kind === "bidi") {
			signal();
			stream = control;
		} else {
			const incoming = await nextWithTimeout(
				session.incomingUnidirectionalStreams()[Symbol.asyncIterator](),
				WAIT_MS,
				"incoming uni",
			);
			if (incoming.done) throw new Error("no incoming stream");
			stream = incoming.value;
			if (mode === "late") signal();
		}
		if (mode === "late") await withTimeout(session.closed, WAIT_MS, "closed");
		let bytes = 0;
		let mismatch = -1;
		let end = "end";
		try {
			await forEachWithTimeout(stream, WAIT_MS, "read", (chunk) => {
				if (bytes === 0 && kind === "uni" && mode !== "late") signal();
				const data = chunk as Buffer;
				if (mismatch === -1) {
					for (let i = 0; i < data.length; i++)
						if (data[i] !== payloadByte(bytes + i)) {
							mismatch = bytes + i;
							break;
						}
				}
				bytes += data.byteLength;
			});
		} catch (err) {
			const failure = err;
			expect(failure, "typed stream closure error").toBeInstanceOf(
				WebTransportError,
			);
			end = (failure as WebTransportError).code;
		}
		// A rejected onSession also ends a pending read with E_SESSION_CLOSED.
		// Require the intentional close after all writes in every mode.
		expect(
			await withTimeout(session.closed, WAIT_MS, "server close pair"),
		).toEqual({
			code: 4000,
			reason: "done",
		});
		expect(finished, "finished late-read premise").toBe(mode !== "unfinished");
		expect(bytes, "no more bytes than offered").toBeLessThanOrEqual(
			mode === "late" ? LATE_BYTES : BYTES,
		);
		if (mode === "unfinished" && kind === "uni")
			expect(bytes).toBeGreaterThan(0);
		expect(
			mismatch,
			mode === "unfinished"
				? "unfinished stream prefix integrity"
				: "first corrupt payload offset",
		).toBe(-1);
		return { bytes, end };
	} finally {
		await withTimeout(server.close(), WAIT_MS, "server shutdown");
	}
}

describe("a native client's Node stream when the server finishes it and closes the session", () => {
	for (const kind of ["bidi", "uni"] as const) {
		it(`${kind}: a stream being read gets every byte and a clean end`, async () => {
			for (let i = 0; i < 5; i++) {
				expect(await serverSendsThenCloses(kind, "reading")).toEqual({
					bytes: BYTES,
					end: "end",
				});
			}
		}, 60_000);

		it(`${kind}: a stream first read after the session closed fails with E_SESSION_CLOSED`, async () => {
			expect(await serverSendsThenCloses(kind, "late")).toEqual({
				bytes: 0,
				end: "E_SESSION_CLOSED",
			});
		}, 30_000);

		it(`${kind}: a stream the server left unfinished fails with E_SESSION_CLOSED`, async () => {
			expect(await serverSendsThenCloses(kind, "unfinished")).toMatchObject({
				end: "E_SESSION_CLOSED",
			});
		}, 30_000);
	}
});
