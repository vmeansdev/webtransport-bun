import { describe, expect, test } from "bun:test";
import { connectWasm, createWasmServer } from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// Soft-skip when pkg is absent (local `bun test packages/`). With
// WEBTRANSPORT_REQUIRE_WASM=1 the helper throws at import time instead.
const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

describe("wasm backend over real Bun UDP (P5)", () => {
	test.skipIf(!wasmAvailable)(
		"wasm server <-> wasm client over localhost UDP: datagram + bidi echo",
		async () => {
			const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
			const PORT = serverUdp.localPort as number;
			const echoed = Promise.withResolvers<void>();
			echoed.promise.catch(() => {});
			const server = createWasmServer(
				wasm,
				serverUdp,
				(session) => {
					session.onDatagram((d) => session.sendDatagram(d));
					session.onIncomingStream((stream) => {
						stream.onData((data, fin) => {
							if (data.length > 0 && stream.write(data) !== data.byteLength) {
								echoed.reject(new Error("short UDP echo write"));
								return;
							}
							if (fin) echoed.resolve(stream.finish());
						});
					});
				},
				`127.0.0.1:${PORT}`,
				"127.0.0.1:0",
			);

			const clientUdp = await BunUdpTransport.connect("127.0.0.1", PORT);
			const { session, manager } = await connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
			);

			try {
				const dgram: Uint8Array[] = [];
				session.onDatagram((d) => {
					dgram.push(d.slice());
				});
				await session.sendDatagram(new TextEncoder().encode("udp-dg"));

				const dl = Date.now() + 5000;
				while (!dgram.length && Date.now() < dl) await Bun.sleep(10);
				expect(dgram, "exact UDP echo bytes").toEqual([
					new TextEncoder().encode("udp-dg"),
				]);
				const stream = session.createBidirectionalStream();
				const echo: Uint8Array[] = [];
				const receivedFin = Promise.withResolvers<void>();
				stream.onData((data, fin) => {
					if (data.length > 0) echo.push(data.slice());
					if (fin) receivedFin.resolve();
				});
				await withTimeout(
					stream.writeAll(new TextEncoder().encode("udp-stream")),
					5000,
					"UDP stream write",
				);
				await withTimeout(
					Promise.all([stream.finish(), echoed.promise, receivedFin.promise]),
					5000,
					"both UDP stream FINs",
				);
				expect(Buffer.concat(echo)).toEqual(Buffer.from("udp-stream"));
			} finally {
				try {
					await withTimeout(
						Promise.all([manager.close(), server.close()]),
						3000,
						"UDP echo shutdown",
					);
				} finally {
					clientUdp.close();
					serverUdp.close();
				}
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"two clients <-> one server over localhost UDP: datagram isolation",
		async () => {
			const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
			const PORT = serverUdp.localPort as number;
			const server = createWasmServer(
				wasm,
				serverUdp,
				(session) => {
					session.onDatagram((d) => session.sendDatagram(d)); // echo to origin
				},
				`127.0.0.1:${PORT}`,
				"127.0.0.1:0",
			);

			const clientAUdp = await BunUdpTransport.connect("127.0.0.1", PORT);
			const clientBUdp = await BunUdpTransport.connect("127.0.0.1", PORT);
			const { session: a, manager: aMgr } = await connectWasm(
				wasm,
				clientAUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
			);
			const { session: b, manager: bMgr } = await connectWasm(
				wasm,
				clientBUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${PORT}`,
			);

			try {
				const seenA: Uint8Array[] = [];
				const seenB: Uint8Array[] = [];
				a.onDatagram((d) => {
					seenA.push(d.slice());
				});
				b.onDatagram((d) => {
					seenB.push(d.slice());
				});
				await Promise.all([
					a.sendDatagram(new TextEncoder().encode("alpha-payload")),
					b.sendDatagram(new TextEncoder().encode("bravo-payload")),
				]);
				await waitFor(
					() => seenA.length > 0 && seenB.length > 0,
					Boolean,
					5000,
					10,
					"echoes on both sessions",
				);
				// Include earlier deliveries too, so a correct final echo cannot mask a misroute.
				expect(seenA, "exact alpha bytes").toEqual([
					new TextEncoder().encode("alpha-payload"),
				]);
				expect(seenB, "exact bravo bytes").toEqual([
					new TextEncoder().encode("bravo-payload"),
				]);
			} finally {
				try {
					await withTimeout(
						Promise.all([aMgr.close(), bMgr.close(), server.close()]),
						3000,
						"UDP isolation shutdown",
					);
				} finally {
					clientAUdp.close();
					clientBUdp.close();
					serverUdp.close();
				}
			}
		},
	);
});
