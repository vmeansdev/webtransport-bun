import { describe, expect, test } from "bun:test";
import { connectWasm } from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import {
	generateCert,
	type WasmCertModule,
} from "../../../src/wasm/server/wasm-cert.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { forEachWithTimeout, withTimeout } from "../../helpers/harness.js";
import {
	isWasmRequired,
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// Cross-stack interop: our wasm WebTransport CLIENT against the native Rust
// (wtransport) SERVER over real localhost UDP. Exercises whether our hand-rolled
// minimal H3/WebTransport layer interoperates with a full H3 server.
//
// Skipped unless both the wasm bundle is built AND the native addon loads
// (run `bun run build:native` first). Live browser interop (wasm server <->
// Chrome native client) is documented in tools/interop/WASM_INTEROP.md.

// Soft-skip when pkg is absent. WEBTRANSPORT_REQUIRE_WASM=1 fails at import via helper.

const native = wasmAvailable
	? await import("../../../src/index.js").catch((error: unknown) => {
			if (isWasmRequired()) throw error;
			return null;
		})
	: null;

describe("wasm client <-> native server interop (P5)", () => {
	test.skipIf(!native)(
		"wasm client establishes a session and echoes a datagram against the native server",
		async () => {
			if (!native) throw new Error("native server unavailable");
			const wasm = (await loadWasmModule()) as WasmModule & WasmCertModule;
			const cert = generateCert(wasm, "localhost", 14);

			const server = native.createServer({
				host: "127.0.0.1",
				// The OS picks the port: a fixed one has collided twice in CI
				// (AddrInUse), with another test and then with something else.
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: async (session) => {
					await forEachWithTimeout(
						session.incomingDatagrams(),
						5000,
						"wasm native interop server incoming datagram",
						async (d) => {
							await session.sendDatagram(d);
						},
					);
				},
			});

			const PORT = server.address.port;

			try {
				const udp = await BunUdpTransport.connect("127.0.0.1", PORT);
				try {
					const { session, manager } = await connectWasm(
						wasm,
						udp,
						"localhost",
						"127.0.0.1:0",
						`127.0.0.1:${PORT}`,
					);

					try {
						const echo = Promise.withResolvers<Uint8Array>();
						session.onDatagram((d) => echo.resolve(d.slice()));
						const payload = new TextEncoder().encode("interop");
						await withTimeout(
							session.sendDatagram(payload.slice()),
							3000,
							"interop send",
						);
						expect(
							await withTimeout(echo.promise, 5000, "interop echo"),
						).toEqual(payload);
					} finally {
						await manager.close();
					}
				} finally {
					await udp.close();
				}
			} finally {
				await server.close?.();
			}
		},
	);
});
