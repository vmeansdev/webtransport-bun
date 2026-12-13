import { describe, expect, test } from "bun:test";
import { connectWasm, createWasmServer } from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { waitFor } from "../../helpers/harness.js";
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
			const server = createWasmServer(
				wasm,
				serverUdp,
				(session) => {
					session.onDatagram((d) => session.sendDatagram(d));
					session.onIncomingStream((stream) => {
						stream.onData((data) => {
							if (data.length > 0) stream.write(data);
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

			let dgram: Uint8Array | null = null;
			session.onDatagram((d) => {
				dgram = d.slice();
			});
			await session.sendDatagram(new TextEncoder().encode("udp-dg"));

			const dl = Date.now() + 5000;
			while (dgram === null && Date.now() < dl) await Bun.sleep(10);
			expect(dgram).not.toBeNull();
			expect(new TextDecoder().decode(dgram as unknown as Uint8Array)).toBe(
				"udp-dg",
			);

			const stream = session.createBidirectionalStream();
			const echo: Uint8Array[] = [];
			stream.onData((data) => {
				if (data.length > 0) echo.push(data.slice());
			});
			await stream.writeAll(new TextEncoder().encode("udp-stream"));

			await waitFor(
				() => Buffer.concat(echo).length,
				(n) => n >= 10,
				5000,
				10,
				"stream echo",
			);
			expect(Buffer.concat(echo)).toEqual(Buffer.from("udp-stream"));

			manager.close();
			server.close();
			clientUdp.close();
			serverUdp.close();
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

			const decoder = new TextDecoder();
			const seenA: string[] = [];
			const seenB: string[] = [];
			a.onDatagram((d) => {
				seenA.push(decoder.decode(d));
			});
			b.onDatagram((d) => {
				seenB.push(decoder.decode(d));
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
			expect(seenA).toEqual(["alpha-payload"]);
			expect(seenB).toEqual(["bravo-payload"]);

			aMgr.close();
			bMgr.close();
			server.close();
			clientAUdp.close();
			clientBUdp.close();
			serverUdp.close();
		},
	);
});
