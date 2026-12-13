// Regression tests for the deep-review fixes: cert pinning, ready rejection,
// per-session close semantics, close-code propagation, and IPv6 addressing.

import { describe, expect, test } from "bun:test";
import { E_TLS } from "../../../src/shared/errors.js";
import {
	connectWasm,
	serveOverUdp,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { formatAddr } from "../../../src/wasm/endpoint/endpoint.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// Soft-skip when pkg is absent (local `bun test packages/`). With
// WEBTRANSPORT_REQUIRE_WASM=1 the helper throws at import time instead.
const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const enc = new TextEncoder();
const dec = new TextDecoder();

// Binds an OS-assigned port: fixed ports collided with other suites' sockets
// on shared CI runners (EADDRINUSE).
async function startEchoServer() {
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = udp.localPort as number;
	const sessions: WasmSession[] = [];
	const { manager, certHashBase64 } = await serveOverUdp(
		wasm,
		() => Promise.resolve(udp),
		{
			localAddress: "127.0.0.1",
			localPort: port,
			onSession: (session) => {
				sessions.push(session);
				session.onDatagram((d) => session.sendDatagram(d));
			},
		},
	);
	return { udp, port, manager, certHashBase64, sessions };
}

describe("formatAddr (IPv6 vs IPv4)", () => {
	test("brackets IPv6 hosts, leaves IPv4 bare", () => {
		expect(formatAddr({ address: "127.0.0.1", port: 443 })).toBe(
			"127.0.0.1:443",
		);
		expect(formatAddr({ address: "::1", port: 443 })).toBe("[::1]:443");
		expect(formatAddr({ address: "2001:db8::1", port: 5000 })).toBe(
			"[2001:db8::1]:5000",
		);
	});
});

describe("cert pinning (serverCertificateHashes model)", () => {
	test.skipIf(!wasmAvailable)(
		"correct hash connects; wrong hash rejects",
		async () => {
			const srv = await startEchoServer();
			const PORT = srv.port;

			// Correct pin: session establishes and echoes.
			const udpOk = await BunUdpTransport.connect("127.0.0.1", PORT);
			const ok = await connectWasm(
				wasm,
				udpOk,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: srv.certHashBase64 },
			);
			const got = new Promise<string>((res) =>
				ok.session.onDatagram((d) => res(dec.decode(d))),
			);
			await ok.session.sendDatagram(enc.encode("pinned-ok"));
			expect(await withTimeout(got, 5000, "pinned echo")).toBe("pinned-ok");
			await ok.manager.close();
			udpOk.close();

			// Wrong pin: the TLS handshake must fail and connectWasm reject with
			// the TLS reason (alert 49, access_denied) rather than an opaque
			// pre-establishment close.
			const wrongHash = btoa(String.fromCharCode(...new Uint8Array(32)));
			const udpBad = await BunUdpTransport.connect("127.0.0.1", PORT);
			const rejected = await connectWasm(
				wasm,
				udpBad,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: wrongHash },
			).then(
				() => null,
				(error: unknown) => error,
			);
			expect((rejected as { code?: string }).code).toBe(E_TLS);
			expect(rejected).toMatchObject({
				message: "E_TLS: handshake failed with TLS alert 49",
			});
			udpBad.close();

			await srv.manager.close();
		},
		30_000,
	);
});

describe("connection lifecycle", () => {
	test.skipIf(!wasmAvailable)(
		"ready rejects when the server is unreachable",
		async () => {
			// Keep the peer port reserved and discard every handshake packet.
			const sink = await BunUdpTransport.bind("127.0.0.1", 0);
			try {
				const port = sink.localPort as number;
				const udp = await BunUdpTransport.connect("127.0.0.1", port);
				try {
					const t0 = performance.now();
					await expect(
						connectWasm(
							wasm,
							udp,
							"localhost",
							"127.0.0.1:0",
							`127.0.0.1:${port}`,
							{
								limits: { handshakeTimeoutMs: 100, idleTimeoutMs: 1000 },
							},
						),
					).rejects.toMatchObject({ code: "E_HANDSHAKE_TIMEOUT" });
					const elapsed = performance.now() - t0;
					// Allow one millisecond of timer quantization.
					expect(elapsed).toBeGreaterThanOrEqual(99);
					expect(elapsed).toBeLessThan(1_000);
				} finally {
					udp.close();
				}
			} finally {
				sink.close();
			}
		},
		30_000,
	);

	test.skipIf(!wasmAvailable)(
		"closing one server session leaves the other client connected",
		async () => {
			const srv = await startEchoServer();
			const PORT = srv.port;

			const udpA = await BunUdpTransport.connect("127.0.0.1", PORT);
			const a = await connectWasm(
				wasm,
				udpA,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: srv.certHashBase64 },
			);
			const udpB = await BunUdpTransport.connect("127.0.0.1", PORT);
			const b = await connectWasm(
				wasm,
				udpB,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: srv.certHashBase64 },
			);
			expect(srv.sessions.length).toBe(2);

			// Server closes A's session with an application code; the
			// WT_CLOSE_SESSION capsule carries both code and reason to A
			// promptly (not after a 10s idle timeout).
			const t0 = Date.now();
			srv.sessions[0]?.close({ code: 42, reason: "kick" });
			const aClosed = await withTimeout(a.session.closed, 5000, "peer close");
			expect(aClosed.code).toBe(42);
			expect(aClosed.reason).toBe("kick");
			expect(Date.now() - t0).toBeLessThan(5_000);

			// B keeps working on the same endpoint.
			const echoed = new Promise<string>((res) =>
				b.session.onDatagram((d) => res(dec.decode(d))),
			);
			await b.session.sendDatagram(enc.encode("b-alive"));
			expect(await withTimeout(echoed, 5000, "live session echo")).toBe(
				"b-alive",
			);

			await a.manager.close();
			await b.manager.close();
			udpA.close();
			udpB.close();
			await srv.manager.close();
		},
		30_000,
	);

	test.skipIf(!wasmAvailable)(
		"a server drain resolves the client's draining without closing it",
		async () => {
			const srv = await startEchoServer();
			const PORT = srv.port;
			const udp = await BunUdpTransport.connect("127.0.0.1", PORT);
			const c = await connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: srv.certHashBase64 },
			);

			let draining = false;
			void c.session.draining.then(() => {
				draining = true;
			});
			await Bun.sleep(0);
			expect(draining).toBe(false);
			expect(srv.sessions[0]?.drain()).toBe(true);
			await withTimeout(c.session.draining, 5000, "session drain");

			// Draining is advisory: the session still works afterwards.
			const echoed = new Promise<string>((res) =>
				c.session.onDatagram((d) => res(dec.decode(d))),
			);
			await c.session.sendDatagram(enc.encode("still-here"));
			expect(await withTimeout(echoed, 5000, "live session echo")).toBe(
				"still-here",
			);

			await c.manager.close();
			udp.close();
			await srv.manager.close();
		},
		30_000,
	);

	test.skipIf(!wasmAvailable)(
		"draining still resolves on a local close when the peer never drains",
		async () => {
			const srv = await startEchoServer();
			const PORT = srv.port;
			const udp = await BunUdpTransport.connect("127.0.0.1", PORT);
			const c = await connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
				{ certHashBase64: srv.certHashBase64 },
			);

			let draining = false;
			void c.session.draining.then(() => {
				draining = true;
			});
			await Bun.sleep(0);
			expect(draining).toBe(false);
			c.session.close({ code: 7, reason: "local" });
			await withTimeout(c.session.draining, 5000, "session drain");

			await c.manager.close();
			udp.close();
			await srv.manager.close();
		},
		30_000,
	);
});
