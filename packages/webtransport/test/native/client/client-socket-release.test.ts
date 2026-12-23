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
// Darwin sys/proc_info.h: PROC_PIDLISTFDS = 1, each proc_fdinfo is
// an int32 fd and a uint32 type. Enumerate sockets directly, without
// walking mounted file systems (lsof warnings can mask an empty result).
const lib = process.platform === "darwin" ? (await import("bun:ffi")).dlopen(
    "/usr/lib/libproc.dylib",
    {proc_pidinfo: {args:["i32","i32","u64","ptr","i32"],returns:"i32"}},
) : null;
function sockets() {
	if (process.platform === "linux") {
		return readdirSync("/proc/self/fd").filter((fd) => {
			try { return readlinkSync("/proc/self/fd/" + fd).startsWith("socket:"); } catch (error) { if (error.code === "ENOENT") return false; throw error; }
		}).length;
	}
	if (!lib) throw new Error("unsupported socket census");
	const words = new Uint32Array(2 * 4096);
	const bytes = lib.symbols.proc_pidinfo(process.pid, 1, 0n, words, words.byteLength);
	if (bytes <= 0 || bytes % 8 !== 0 || bytes >= words.byteLength) {
		throw new Error("incomplete descriptor census: " + bytes);
	}
	let count = 0;
	for (let i = 1; i < bytes / 4; i += 2) {
		if (words[i] === 2) count++; // PROX_FDTYPE_SOCKET
	}
	return count;
}
const url = "https://127.0.0.1:${server.address.port}/";
const before = sockets();
let live;
const held = [];
const clients = new WeakSet();
const streams = new WeakSet();
const write = stream => new Promise((resolve,reject) => stream.write(new Uint8Array([1]), error => error ? reject(new Error("each retained stream must accept a write", {cause:error})) : resolve()));
for (let i = 0; i < 20; i++) {
	const s = await connect(url, { tls: { insecureSkipVerify: true } });
	clients.add(s);held.push(s);
	if (i === 0) live = sockets();
	if (${withStreams}) {
		const bidi = await s.createBidirectionalStream();
		const uni = await s.createUnidirectionalStream();
		streams.add(bidi); streams.add(uni);
		bidi.on("error", () => {});
		uni.on("error", () => {});
		await write(bidi);await write(uni);held.push(bidi, uni);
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
report({ before, live, after, held: held.length, clients: held.filter(x=>clients.has(x)).length, streams: held.filter(x=>streams.has(x)).length, unique: new Set(held).size });
`,
						{ WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1" },
						30_000,
					);
					const { before, live, after, held, clients, streams, unique } =
						childResult(run);
					// A broken census must not pass just because it always returns zero.
					expect(live).toBeGreaterThan(before);
					// Every session is still referenced, so nothing here waits on a GC.
					expect(held).toBe(withStreams ? 60 : 20);
					expect(clients, "every closed client identity retained").toBe(20);
					expect(streams, "retain each original stream").toBe(
						withStreams ? 40 : 0,
					);
					expect(unique).toBe(held);
					expect(after, "no retained socket after close").toBe(before);
				} finally {
					await server.close();
				}
			},
			40_000,
		);
	}
});
