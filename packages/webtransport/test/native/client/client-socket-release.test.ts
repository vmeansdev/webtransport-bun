import { describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";

const INDEX = resolve(import.meta.dir, "../../../src/index.ts");

// Each native connect binds its own UDP socket. A closed session used to keep
// it until JavaScript garbage-collected the session (its connection stayed in
// the handle and in request loops waiting on the handle), and the
// closing-connection registry kept it even after that: 20 connect/close cycles
// left 20 sockets bound for the life of the process.
//
// Stream objects the application still holds after the session ended kept
// the connection too (each native stream handle owned a quinn stream, which
// owns the connection), so the case that keeps them referenced pins that.
describe("a closed native client session gives its UDP socket back", () => {
	for (const withStreams of [false, true]) {
		it.skipIf(process.platform === "win32")(
			withStreams
				? "without a garbage collection, with its stream objects still referenced"
				: "without a garbage collection",
			async () => {
				const cert = generateCertForNames(["localhost", "127.0.0.1"]);
				if (!cert) return;
				const server = createServer({
					port: 0,
					host: "127.0.0.1",
					tls: { certPem: cert.certPem, keyPem: cert.keyPem },
					rateLimits: {
						handshakesPerSec: 1000,
						handshakesBurst: 1000,
						handshakesBurstPerPrefix: 1000,
					},
					onSession: () => {},
				});
				const dir = mkdtempSync(join(tmpdir(), "wt-socket-release-"));
				try {
					const script = join(dir, "client.ts");
					writeFileSync(
						script,
						`import { readdirSync, readlinkSync } from "node:fs";
import { connect } from ${JSON.stringify(INDEX)};
function sockets() {
	if (process.platform === "linux") {
		return readdirSync("/proc/self/fd").filter((fd) => {
			try { return readlinkSync("/proc/self/fd/" + fd).startsWith("socket:"); } catch { return false; }
		}).length;
	}
	const out = Bun.spawnSync(["lsof", "-a", "-p", String(process.pid), "-i", "UDP"]).stdout.toString().trim();
	return out ? out.split("\\n").length - 1 : 0;
}
const url = "https://127.0.0.1:${server.address.port}/";
const before = sockets();
const held = [];
for (let i = 0; i < 20; i++) {
	const s = await connect(url, { tls: { insecureSkipVerify: true } });
	held.push(s);
	if (${withStreams}) {
		const bidi = await s.createBidirectionalStream();
		const uni = await s.createUnidirectionalStream();
		await new Promise((r) => bidi.write(new Uint8Array([1]), r));
		await new Promise((r) => uni.write(new Uint8Array([1]), r));
		bidi.on("error", () => {});
		uni.on("error", () => {});
		held.push(bidi, uni);
	}
	s.close();
	await Promise.race([s.closed.catch(() => {}), Bun.sleep(2000)]);
}
let after = sockets();
const deadline = Date.now() + 5000;
while (after > before && Date.now() < deadline) {
	await Bun.sleep(50);
	after = sockets();
}
console.log(JSON.stringify({ before, after, held: held.length }));
process.exit(0);
`,
					);
					const child = Bun.spawn([process.execPath, script], {
						env: {
							...process.env,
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
					const { before, after, held } = JSON.parse(line ?? "{}");
					// Every session is still referenced, so nothing here waits on a GC.
					expect(held).toBe(withStreams ? 60 : 20);
					expect(after).toBe(before);
				} finally {
					rmSync(dir, { recursive: true, force: true });
					await server.close();
				}
			},
			40_000,
		);
	}
});
