import { describe, expect, it } from "bun:test";
import { once } from "node:events";
import type { Duplex } from "node:stream";
import { connect, createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";

const TOTAL = 1024 * 1024;
const CHUNK = 16 * 1024;

// One byte budget used to serve both directions of a bidi stream: writes
// queued faster than the peer drained them filled it, the receive side could
// not reserve, nothing was read, and an echo of 1 MiB in 16 KiB writes stalled
// at ~55 KB with E_BACKPRESSURE_TIMEOUT at default limits. With many busy
// streams the shared session budget deadlocked the same way.
async function echoThrough(stream: Duplex, id: number): Promise<number> {
	const payload = Buffer.alloc(TOTAL);
	for (let offset = 0; offset < TOTAL; offset += 4) {
		payload.writeUInt32BE(id * TOTAL + offset, offset);
	}
	const chunks: Buffer[] = [];
	stream.on("data", (chunk: Uint8Array) => {
		chunks.push(Buffer.from(chunk));
	});
	const echoed = once(stream, "end");
	const send = async () => {
		for (let sent = 0; sent < TOTAL; sent += CHUNK) {
			if (!stream.write(payload.subarray(sent, sent + CHUNK))) {
				await once(stream, "drain");
			}
		}
		stream.end();
	};
	await withTimeout(Promise.all([send(), echoed]), 20_000, `echo stream ${id}`);
	const received = Buffer.concat(chunks);
	expect(received.equals(payload)).toBe(true);
	return received.length;
}

describe("bidi streams with both directions busy do not stall", () => {
	for (const streams of [1, 16]) {
		it(`echoes 1 MiB in 16 KiB writes on ${streams} concurrent stream(s)`, async () => {
			const cert = generateCertForNames(["localhost", "127.0.0.1"]);
			const server = createServer({
				port: 0,
				host: "127.0.0.1",
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: async (session) => {
					const incoming = session.incomingBidirectionalStreams.getReader();
					for (;;) {
						const next = await readWithTimeout(
							incoming,
							30_000,
							"server incoming bidi stream",
						);
						if (next.done) break;
						const { readable, writable } = next.value;
						void readable.pipeTo(writable).catch(() => {});
					}
				},
			});
			try {
				const client = await connect(
					`https://127.0.0.1:${server.address.port}/`,
					{ tls: { insecureSkipVerify: true } },
				);
				const opened = await Promise.all(
					Array.from({ length: streams }, () =>
						client.createBidirectionalStream(),
					),
				);
				const received = await Promise.all(opened.map(echoThrough));
				expect(received).toEqual(opened.map(() => TOTAL));
				client.close();
			} finally {
				await server.close();
				cert.cleanup();
			}
		}, 60_000);
	}
});
