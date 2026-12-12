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
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout, sleep, withTimeout } from "../../helpers/harness.js";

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

async function readOutcome(readable: ReadableStream<Uint8Array>) {
	const reader = readable.getReader();
	let got = 0;
	try {
		for (;;) {
			const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
			if (done) return `end ${got}`;
			got += value.byteLength;
		}
	} catch (err) {
		return `error after ${got}: ${(err as { code?: string }).code ?? err}`;
	}
}

describe("native uni end(data) then destroy()", () => {
	it("never reads as a clean end of truncated data", async () => {
		if (!cert) throw new Error("certificate generation failed");
		const sessions: ServerSession[] = [];
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		const client = await connect(`https://127.0.0.1:${server.address.port}/`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			await withTimeout(
				(async () => {
					while (sessions.length === 0) await sleep(5);
				})(),
				WAIT_MS,
				"server session",
			);
			const incoming = sessions[0]!.incomingUnidirectionalStreams.getReader();
			const outcomes: string[] = [];
			for (let i = 0; i < ROUNDS; i++) {
				const stream = (await client.createUnidirectionalStream()) as Writable;
				stream.on("error", () => {});
				stream.end(Buffer.alloc(SIZE, 7));
				stream.destroy();
			}
			// Judge every stream that reached the server; the accept that
			// finds none left times out and ends the loop.
			for (;;) {
				const next = await readWithTimeout(
					incoming,
					ARRIVAL_MS,
					"incoming",
				).catch(() => null);
				if (!next?.value) break;
				outcomes.push(await readOutcome(next.value));
			}
			expect(outcomes.length).toBeGreaterThan(0);
			const truncated = outcomes.filter(
				(o) => o.startsWith("end ") && o !== `end ${SIZE}`,
			);
			expect(truncated).toEqual([]);
		} finally {
			client.close();
			await withTimeout(server.close(), WAIT_MS, "server close");
		}
	}, 60_000);
});
