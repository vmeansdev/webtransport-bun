/**
 * A native client sends 1200 datagrams unpaced to a WASM server in the same
 * process, whose acknowledgements lag behind while the sending loop holds the
 * thread: the client's QUIC transport drops the oldest queued datagrams from
 * its full send buffer. Every datagram must be accounted for: delivered,
 * dropped by the server, or counted in the client session's
 * `datagramsDroppedOutgoing` (docs/METRICS.md), which keeps its value after
 * the session closes.
 */
import { describe, expect, it } from "bun:test";
import { connect, type ClientSession } from "../../src/index.js";
import type { WasmServerSession } from "../../src/wasm/server/wasm-server-session.js";
import { createServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { nextWithTimeout, sleep, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const SENDS = 1200;
const WAIT_MS = 5000;

describe.skipIf(!wasmAvailable)(
	"native client datagram send-buffer evictions",
	() => {
		it("every unpaced datagram is delivered, dropped by the server, or counted as dropped outgoing", async () => {
			const wasm = await loadWasmModule();
			const cert = JSON.parse(
				wasm.wt_generate_cert(
					"localhost",
					14,
					Math.floor(Date.now() / 1000) - 60,
				),
			) as { certPem: string; keyPem: string; hashBase64: string };
			const udp = await BunUdpTransport.bind("127.0.0.1", 0);
			const sessions: WasmServerSession[] = [];
			const server = await createServer({
				host: "127.0.0.1",
				port: udp.localPort ?? 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				wasm,
				bind: async () => udp,
				limits: {
					maxQueuedBytesPerSession: 65536,
					maxQueuedBytesPerStream: 65536,
				},
				rateLimits: { datagramsPerSec: 1_000_000, datagramsBurst: 1_000_000 },
				onSession: (session) => {
					sessions.push(session);
				},
			});
			let client: ClientSession | undefined;
			try {
				client = await withTimeout(
					connect(`https://127.0.0.1:${udp.localPort}`, {
						serverCertificateHashes: [
							{
								algorithm: "sha-256",
								value: Buffer.from(cert.hashBase64, "base64"),
							},
						],
					}),
					WAIT_MS,
					"connect",
				);
				for (let i = 0; i < 50 && sessions.length === 0; i++) await sleep(20);
				const session = sessions[0];
				if (!session) throw new Error("no server session");
				for (let i = 0; i < SENDS; i++) {
					await withTimeout(
						client.sendDatagram(new Uint8Array(500)),
						WAIT_MS,
						"send",
					);
				}
				await sleep(800);
				const incoming = session.incomingDatagrams()[Symbol.asyncIterator]();
				let delivered = 0;
				while (delivered <= SENDS) {
					let expired = false;
					const next = await nextWithTimeout(incoming, 600, "datagram", () => {
						expired = true;
					}).catch((error: unknown) => {
						if (!expired) throw error;
						return null;
					});
					if (next === null) break;
					expect(next.done).not.toBe(true);
					delivered++;
				}
				expect(delivered).toBeLessThanOrEqual(SENDS);
				const serverDropped = server.metricsSnapshot().datagramsDropped;
				const outgoing = client.metricsSnapshot().datagramsDroppedOutgoing ?? 0;
				expect(outgoing).toBeGreaterThan(0);
				expect(delivered + serverDropped + outgoing).toBe(SENDS);
				client.close();
				await withTimeout(client.closed, WAIT_MS, "closed");
				expect(client.metricsSnapshot().datagramsDroppedOutgoing).toBe(
					outgoing,
				);
			} finally {
				client?.close();
				await withTimeout(server.close(), WAIT_MS, "server close");
			}
		}, 30_000);
	},
);
