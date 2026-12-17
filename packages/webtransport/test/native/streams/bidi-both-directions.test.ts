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
	const expected = Buffer.from(payload);
	const chunks: Buffer[] = [];
	let writes = 0;
	stream.on("data", (chunk: Uint8Array) => {
		chunks.push(Buffer.from(chunk));
	});
	const echoed = once(stream, "end");
	const send = async () => {
		for (let sent = 0; sent < TOTAL; sent += CHUNK) {
			writes++;
			if (!stream.write(payload.subarray(sent, sent + CHUNK))) {
				await once(stream, "drain");
			}
		}
		stream.end();
	};
	await withTimeout(Promise.all([send(), echoed]), 20_000, `echo stream ${id}`);
	const received = Buffer.concat(chunks);
	expect(received.byteLength, "one MiB in sixteen KiB writes").toBe(1_048_576);
	expect(writes, "write exactly sixty four chunks").toBe(64);
	expect(received.equals(expected)).toBe(true);
	return received.length;
}

describe("bidi streams with both directions busy do not stall", () => {
	for (const streams of [1, 16]) {
		it(`echoes 1 MiB in 16 KiB writes on ${streams} concurrent stream(s)`, async () => {
			const cert = generateCertForNames(["localhost", "127.0.0.1"]);
			const completion = Promise.withResolvers<void>();
			void completion.promise.catch(() => {});
			const server = createServer({
				port: 0,
				host: "127.0.0.1",
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: async (session) => {
					const incoming = session.incomingBidirectionalStreams.getReader();
					const tasks: Promise<void>[] = [];
					try {
						for (let i = 0; i < streams; i++) {
							const next = await readWithTimeout(
								incoming,
								30_000,
								"server incoming bidi stream",
							);
							if (next.done)
								throw new Error("session ended during stream setup");
							const { readable, writable } = next.value;
							const task = readable.pipeTo(writable);
							void task.catch(() => {});
							tasks.push(task);
						}
						await Promise.all(tasks);
						completion.resolve();
					} catch (error) {
						completion.reject(error);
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
				expect(opened, "open the requested concurrent streams").toHaveLength(
					streams,
				);
				const received = await Promise.all(opened.map(echoThrough));
				await expect(
					withTimeout(completion.promise, 20000, "echo finish"),
					"every echo must complete",
				).resolves.toBeUndefined();
				expect(received).toEqual(Array(streams).fill(1_048_576));
				client.close();
			} finally {
				await server.close();
				cert.cleanup();
			}
		}, 60_000);
	}
});
