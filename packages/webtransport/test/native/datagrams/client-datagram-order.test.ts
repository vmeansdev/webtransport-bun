import { describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { forEachWithTimeout, withTimeout } from "../../helpers/harness.js";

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
		let invalid = 0;
		let receiveError: unknown;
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
						if (d.byteLength !== 8) {
							invalid++;
							return;
						}
						if (d.subarray(4).some((b) => b !== 0))
							throw new Error("each payload must retain zero padding");
						received.push(
							new DataView(d.buffer, d.byteOffset, d.byteLength).getUint32(0),
						);
					},
				).catch((error) => {
					receiveError = error;
				});
			},
		});
		const dir = mkdtempSync(join(tmpdir(), "wt-client-dgram-order-"));
		try {
			const script = join(dir, "client.ts");
			writeFileSync(
				script,
				`import { connect } from ${JSON.stringify(INDEX)};
const s = await connect("https://127.0.0.1:${server.address.port}/", { tls: { insecureSkipVerify: true } });
const {__TESTING__}=await import(${JSON.stringify(resolve(import.meta.dir, "../../../src/internal.ts"))});
const proto=__TESTING__.nativeAddonForTests.ClientSessionHandle.prototype;
const park=proto.sendDatagram;
let parked=0;
// Inspect the exact bytes crossing the addon boundary before the network
// can drop packets. Keep the actual native call synchronous in call order.
const entries = [];
proto.sendDatagram = function(data) {
    parked++;
    const bytes = new DataView(data.buffer, data.byteOffset, data.byteLength);
    const entry = { tag: data.length >= 4 ? bytes.getUint32(0) : -1, waits: 0, settled: false,
        valid: data.length === 8 && bytes.getUint32(4) === 0 };
    entries.push(entry);
    const pending = park.call(this, data);
    return {
        then(resolve, reject) {
            entry.waits++;
            return pending.then(value => {
                entry.settled = true;
                resolve(value);
            }, reject);
        },
    };
};
const sends = [];
for (let i = 0; i < 3000; i++) {
	const b = new Uint8Array(8);
	new DataView(b.buffer).setUint32(0, i);
	sends.push(s.sendDatagram(b).then(() => entries[i]?.settled ? "ok" : "premature", (e) => e?.code ?? "error"));
}
const {withTimeout}=await import(${JSON.stringify(resolve(import.meta.dir, "../../helpers/harness.ts"))});const outcomes=await withTimeout(Promise.all(sends),10000,"all 3000 calls must settle");
await Bun.sleep(300);
const tags = entries.every((entry, i) => entry.tag === i);
const waited = entries.every(entry => entry.waits === 1);
const intact = entries.every(entry => entry.valid);
console.log(JSON.stringify({tags,waited,intact,parked,count:outcomes?.length,failed: outcomes ? outcomes.filter((o) => o !== "ok").length : -1 }));
s.close();
await s.closed;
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
			const [exited, stdout, stderr] = await withTimeout(
				Promise.all([
					child.exited,
					new Response(child.stdout).text(),
					new Response(child.stderr).text(),
				]),
				30000,
				"parking sends and both pipes",
			).catch(async (error) => {
				child.kill("SIGKILL");
				await withTimeout(child.exited, 2000, "child reaped");
				throw error;
			});
			expect(exited, stderr).toBe(0);
			const result = JSON.parse(stdout.trim().split("\n").at(-1) ?? "{}");
			expect(result.count, "all 3000 calls must settle").toBe(3000);
			expect(result.parked, "every datagram must take the parking path").toBe(
				3000,
			);
			expect(
				result.failed,
				"every public send must follow native success",
			).toBe(0);
			expect(invalid, "each payload must be eight bytes").toBe(0);
			if (receiveError) throw receiveError;
			expect(result.tags, "each parking tag must match its call index").toBe(
				true,
			);
			expect(result.waited, "each native thenable must be awaited once").toBe(
				true,
			);
			expect(
				result.intact,
				"all native payloads must retain eight bytes and zero padding",
			).toBe(true);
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
