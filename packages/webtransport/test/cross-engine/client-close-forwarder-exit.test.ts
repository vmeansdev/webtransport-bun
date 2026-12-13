/**
 * A native client that closes its session to a wasm server: the wasm server
 * ends the session but keeps the QUIC connection, so the client's datagram
 * receive never ends on its own. Closing must still end the receive task at
 * once, without the addon's "forwarder did not signal exit" line on stderr.
 * Runs in a child so the addon's stderr can be read.
 */
import { describe, expect, test } from "bun:test";
import { fileURLToPath } from "node:url";
import { childResult, runChild } from "../helpers/child.js";
import { wasmAvailable, wasmPkgPath } from "../helpers/wasm-availability.js";

const modulePath = (rel: string) =>
	JSON.stringify(fileURLToPath(new URL(rel, import.meta.url)));

const body = `
const wasm = await import(${JSON.stringify(wasmPkgPath)});
const { createServer } = await import(${modulePath("../../src/wasm/server/wasm-create-server.ts")});
const { BunUdpTransport } = await import(${modulePath("../../src/wasm/transport/bun-udp.ts")});
const { WebTransport } = await import(PUBLIC_MODULE);
const bounded = async (p, ms, what) => {
	let timer;
	try {
		return await Promise.race([p, new Promise((_, reject) => {
			timer = setTimeout(() => reject(new Error(what)), ms);
		})]);
	} finally {
		clearTimeout(timer);
	}
};
const cert = JSON.parse(wasm.wt_generate_cert("localhost", 14, Math.floor(Date.now() / 1000) - 60));
const udp = await BunUdpTransport.bind("127.0.0.1", 0);
const sessions = [];
const server = await createServer({
	host: "127.0.0.1", port: udp.localPort, wasm, bind: async () => udp,
	tls: { certPem: cert.certPem, keyPem: cert.keyPem },
	onSession: (s) => { sessions.push(s); },
});
const closedAfterMs = [];
for (let i = 0; i < 3; i++) {
	const wt = new WebTransport("https://127.0.0.1:" + udp.localPort, {
		serverCertificateHashes: [{ algorithm: "sha-256", value: Buffer.from(cert.hashBase64, "base64") }],
	});
	await bounded(wt.ready, 5000, "ready");
	const started = performance.now();
	wt.close({ closeCode: 3, reason: "bye" });
	await bounded(wt.closed, 5000, "closed");
	closedAfterMs.push(performance.now() - started);
}
await Bun.sleep(1500);
await bounded(server.close(), 5000, "server close");
report({ sessions: sessions.length, closedAfterMs });
`;

describe.skipIf(!wasmAvailable)(
	"native client closing to a wasm server",
	() => {
		test("ends its datagram receive task without the forwarder warning", async () => {
			const run = await runChild(body, {}, 30_000);
			const result = childResult(run);
			expect(result.sessions).toBe(3);
			// A muted warning must not hide a forwarder that always hits
			// FORWARDER_EXIT_WAIT (1 s). Allow one scheduling outlier.
			const elapsed: number[] = result.closedAfterMs;
			expect(elapsed).toHaveLength(3);
			expect(
				elapsed.filter((ms) => ms >= 0 && ms < 1000).length,
			).toBeGreaterThanOrEqual(2);
			expect(run.stderr).not.toContain("forwarder did not signal exit");
		}, 40_000);
	},
);
