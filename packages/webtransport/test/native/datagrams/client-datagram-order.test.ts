import { describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { forEachWithTimeout } from "../../helpers/harness.js";

const INDEX = resolve(import.meta.dir, "../../../src/index.ts");

// A native client send waits (parks) when the session's send channel is full.
// Parked sends used to take their turn in the order their futures first ran
// on the addon's runtime, not the order they were called, so datagrams left
// out of order. `WEBTRANSPORT_DATAGRAM_SEND_SYNC=0` (read at module load, so
// in a child process) sends every datagram through that parking path.
describe("native client datagram sends", () => {
	it("leave in call order when they go through the parking path", async () => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		const received: number[] = [];
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: async (session) => {
				await forEachWithTimeout(
					session.incomingDatagrams(),
					30_000,
					"client-datagram-order server receive",
					(d) => {
						received.push(new DataView(d.buffer, d.byteOffset).getUint32(0));
					},
				).catch(() => {});
			},
		});
		const dir = mkdtempSync(join(tmpdir(), "wt-client-dgram-order-"));
		try {
			const script = join(dir, "client.ts");
			writeFileSync(
				script,
				`import { connect } from ${JSON.stringify(INDEX)};
const s = await connect("https://127.0.0.1:${server.address.port}/", { tls: { insecureSkipVerify: true } });
const sends = [];
for (let i = 0; i < 3000; i++) {
	const b = new Uint8Array(8);
	new DataView(b.buffer).setUint32(0, i);
	sends.push(s.sendDatagram(b).then(() => "ok", (e) => e?.code ?? "error"));
}
const outcomes = await Promise.race([Promise.all(sends), Bun.sleep(10000).then(() => null)]);
await Bun.sleep(300);
console.log(JSON.stringify({ failed: outcomes ? outcomes.filter((o) => o !== "ok").length : -1 }));
s.close();
process.exit(0);
`,
			);
			const child = Bun.spawn([process.execPath, script], {
				env: {
					...process.env,
					WEBTRANSPORT_DATAGRAM_SEND_SYNC: "0",
					WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
				},
				stdout: "pipe",
				stderr: "pipe",
			});
			const exited = await Promise.race([child.exited, Bun.sleep(30_000)]);
			if (exited === undefined) child.kill();
			expect(exited).toBe(0);
			const line = (await new Response(child.stdout).text())
				.trim()
				.split("\n")
				.at(-1);
			expect(JSON.parse(line ?? "{}")).toEqual({ failed: 0 });
			const outOfOrder = received.filter(
				(tag, i) => i > 0 && tag <= (received[i - 1] as number),
			).length;
			expect(received.length).toBeGreaterThan(100);
			expect(outOfOrder).toBe(0);
			expect(received.every((tag) => tag < 3000)).toBe(true);
		} finally {
			rmSync(dir, { recursive: true, force: true });
			await server.close();
		}
	}, 40_000);
});
