/**
 * `end(data)` then `destroy()` at once on a native client's Node uni stream:
 * the destroy can come before the data reaches the addon. The peer must then
 * see the stream fail, never a clean end of stream after fewer bytes than
 * were written. All bytes and a clean end is fine, and so is a stream the
 * peer never sees: a reset that overtakes the stream's header leaves the
 * server nothing to hand to the application.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Writable } from "node:stream";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransportError,
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import {
	nextWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";

const WAIT_MS = 5000;
const SIZE = 64 * 1024;
const ROUNDS = 20;
/** How long the server waits for one more stream before it stops accepting. */
const ARRIVAL_MS = 1000;

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

async function verifyOutcome(readable: ReadableStream<Uint8Array>, prefix = 0) {
	const reader = readable.getReader();
	const chunks: Uint8Array[] = [];
	let total = 0;
	try {
		for (;;) {
			const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
			if (done) break;
			total += value.byteLength;
			if (
				!value.byteLength ||
				total > SIZE + prefix ||
				value.some((byte) => byte !== 7)
			)
				throw new Error("corrupt uni prefix");
			chunks.push(value);
		}
	} catch (err) {
		// In particular, a stalled read or session failure is not a reset.
		const failure = err;
		expect(failure, "typed stream reset required").toBeInstanceOf(
			WebTransportError,
		);
		expect(failure).toMatchObject({
			code: "E_STREAM_RESET",
			streamErrorCode: 0,
			source: "stream",
		});
		return;
	} finally {
		reader.releaseLock();
	}
	expect(Buffer.concat(chunks).equals(Buffer.alloc(SIZE + prefix, 7))).toBe(
		true,
	);
}

describe("native uni end(data) then destroy()", () => {
	it("distinguishes clean FIN from a zero reset on a known prefix", async () => {
		await verifyOutcome(
			new ReadableStream<Uint8Array>({
				start(controller) {
					controller.enqueue(new Uint8Array(SIZE).fill(7));
					controller.close();
				},
			}),
		);
		await verifyOutcome(
			new ReadableStream<Uint8Array>({
				start(controller) {
					controller.error(
						new WebTransportError("E_STREAM_RESET", "reset", {
							source: "stream",
							streamErrorCode: 0,
						}),
					);
				},
			}),
		);
	});
	it("never reads as a clean end of truncated data", async () => {
		expect(SIZE, "64 KiB must be offered").toBe(65536);
		if (!cert) throw new Error("certificate generation failed");
		const accepted = Promise.withResolvers<ServerSession>();
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (s) => {
				accepted.resolve(s);
			},
		});
		const client = await connect(`https://127.0.0.1:${server.address.port}/`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const session = await withTimeout(
				accepted.promise,
				WAIT_MS,
				"server session",
			);
			const incoming =
				session.incomingUnidirectionalStreams[Symbol.asyncIterator]();

			// Force one stream to be visible before the destroy race. Later
			// rounds may legally reset before the application sees a header.
			const control = (await client.createUnidirectionalStream()) as Writable;
			control.on("error", () => {});
			control.write(Buffer.of(7));
			const first = await nextWithTimeout(incoming, WAIT_MS, "visible control");
			if (first.done) throw new Error("session ended before control");
			control.end(Buffer.alloc(SIZE, 7));
			control.destroy();
			expect(
				control.destroyed,
				"destruction of visible control must occur",
			).toBe(true);
			await verifyOutcome(first.value, 1);
			let attempted = 0;

			for (let i = 0; i < ROUNDS; i++) {
				const stream = (await client.createUnidirectionalStream()) as Writable;
				stream.on("error", () => {});
				stream.end(Buffer.alloc(SIZE, 7));
				stream.destroy();
				expect(stream.destroyed).toBe(true);
				attempted++;
			}
			expect(attempted, "exercise twenty destruction races").toBe(20);
			for (let i = 0; i < ROUNDS; i++) {
				let elapsed = false;
				const next = await nextWithTimeout(
					incoming,
					ARRIVAL_MS,
					"incoming",
					() => {
						elapsed = true;
					},
				).catch((error: unknown) => {
					if (!elapsed) throw error;
					return null;
				});
				if (next === null) break;
				if (next.done) throw new Error("session ended during destroy race");
				await verifyOutcome(next.value);
			}
		} finally {
			client.close();
			await withTimeout(server.close(), WAIT_MS, "server close");
		}
	}, 60_000);
});
