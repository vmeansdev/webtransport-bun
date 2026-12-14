import { describe, expect, it } from "bun:test";
import { createServer } from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { childResult, runChild } from "../../helpers/child.js";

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
				try {
					const run = await runChild(
						`import { readdirSync, readlinkSync } from "node:fs";
const { connect } = await import(PUBLIC_MODULE);
function sockets() {
	if (process.platform === "linux") {
		return readdirSync("/proc/self/fd").filter((fd) => {
			try { return readlinkSync("/proc/self/fd/" + fd).startsWith("socket:"); } catch { return false; }
		}).length;
	}
	const probe = Bun.spawnSync(["lsof", "-nP", "-a", "-p", String(process.pid), "-i", "UDP"]);
	const out = probe.stdout.toString().trim();
	// lsof exits 1 with no output when there are no matching descriptors.
	if (probe.exitCode !== 0 && !(probe.exitCode === 1 && !out && !probe.stderr.length)) {
		throw new Error("lsof failed: " + probe.stderr.toString());
	}
	return out ? out.split("\\n").length - 1 : 0;
}
const url = "https://127.0.0.1:${server.address.port}/";
const before = sockets();
let live;
const held = [];
for (let i = 0; i < 20; i++) {
	const s = await connect(url, { tls: { insecureSkipVerify: true } });
	held.push(s);
	if (i === 0) live = sockets();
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
	await s.closed;
}
let after = sockets();
const deadline = Date.now() + 5000;
while (after > before && Date.now() < deadline) {
	await Bun.sleep(50);
	after = sockets();
}
report({ before, live, after, held: held.length });
`,
						{ WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1" },
						30_000,
					);
					const { before, live, after, held } = childResult(run);
					// A broken census must not pass just because it always returns zero.
					expect(live).toBeGreaterThan(before);
					// Every session is still referenced, so nothing here waits on a GC.
					expect(held).toBe(withStreams ? 60 : 20);
					expect(after).toBe(before);
				} finally {
					await server.close();
				}
			},
			40_000,
		);
	}
});
