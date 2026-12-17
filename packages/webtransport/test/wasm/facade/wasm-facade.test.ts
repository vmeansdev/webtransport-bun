import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createUnifiedClient,
	createWasmServer,
	isWasmRuntime,
	selectBackend,
	type WasmStream,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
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

describe("wasm backend facade (P3)", () => {
	test("backend selection defaults to native without UDPSocket", () => {
		// Bun test env has no UDPSocket global.
		expect(isWasmRuntime()).toBe(false);
		expect(selectBackend()).toBe("native");
	});

	test.skipIf(!wasmAvailable)(
		"facade: session + datagram + bidi echo end-to-end",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			const clientAddr = { address: "127.0.0.1", port: 5544 };

			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				(session) => {
					session.onDatagram((d) => session.sendDatagram(d)); // echo datagrams
					session.onIncomingStream((stream: WasmStream) => {
						stream.onData((data, _fin) => {
							if (data.length > 0) stream.write(data); // echo stream data
						});
					});
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
			);

			const { session: client, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);

			// Datagram round-trip via the facade.
			let dgram: Uint8Array | null = null;
			client.onDatagram((d) => {
				dgram = d.slice();
			});
			await client.sendDatagram(new TextEncoder().encode("dg"));

			let dl = Date.now() + 3000;
			while (dgram === null && Date.now() < dl) await Bun.sleep(5);
			expect(dgram).not.toBeNull();
			expect<Uint8Array | null>(dgram, "exact raw echo").toEqual(
				new TextEncoder().encode("dg"),
			);

			// Bidi stream round-trip via the facade.
			const stream = client.createBidirectionalStream();
			const echo: number[] = [];
			stream.onData((data) => {
				echo.push(...data);
			});
			await stream.writeAll(new TextEncoder().encode("stream-hi"));

			dl = Date.now() + 3000;
			while (echo.length < 9 && Date.now() < dl) await Bun.sleep(5);
			expect(echo).toHaveLength(9);
			expect(new TextDecoder().decode(Uint8Array.from(echo))).toBe("stream-hi");

			await clientMgr.close();
			await server.close();
		},
	);

	test.skipIf(!wasmAvailable)(
		"facade session-map: two WasmWebTransport sessions isolate datagrams; over-cap fails",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			const clientAddr = { address: "127.0.0.1", port: 5544 };

			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				(session) => {
					session.onDatagram((d) => {
						void session.sendDatagram(d);
					});
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ wtMaxSessions: 2 },
			);

			// Independently account for actual client UDP traffic, including any ACKs.
			const wire = {
				bytesSent: 0,
				packetsSent: 0,
				bytesReceived: 0,
				packetsReceived: 0,
			};
			const udp = relay.endpoint(clientAddr);
			const observed: typeof udp = {
				send(data, dest) {
					wire.bytesSent += data.byteLength;
					wire.packetsSent++;
					udp.send(data, dest);
				},
				onPacket(receive) {
					udp.onPacket((data, from) => {
						wire.bytesReceived += data.byteLength;
						wire.packetsReceived++;
						receive(data, from);
					});
				},
			};
			let clientManager:
				| Awaited<ReturnType<typeof connectWasm>>["manager"]
				| undefined;
			try {
				const { session: primarySession, manager: clientMgr } =
					await connectWasm(
						wasm,
						observed,
						"localhost",
						"127.0.0.1:5544",
						"127.0.0.1:4433",
					);
				clientManager = clientMgr;
				await withTimeout(primarySession.ready, 5000, "primarySession.ready");

				const secondarySession = await clientMgr.openSession(
					primarySession.conn,
				);
				await withTimeout(
					secondarySession.ready,
					5000,
					"secondarySession.ready",
				);
				expect(primarySession.sessionId).not.toBe(secondarySession.sessionId);

				const before = primarySession.connectionStats();
				const baseline = { ...wire };
				const primaryEcho: Uint8Array[] = [];
				const secondaryEcho: Uint8Array[] = [];
				primarySession.onDatagram((d) => {
					primaryEcho.push(d.slice());
				});
				secondarySession.onDatagram((d) => {
					secondaryEcho.push(d.slice());
				});

				await primarySession.sendDatagram(
					new TextEncoder().encode("facade-primary"),
				);
				await secondarySession.sendDatagram(
					new TextEncoder().encode("facade-secondary"),
				);

				const deadline = Date.now() + 3000;
				while (
					(primaryEcho.length === 0 || secondaryEcho.length === 0) &&
					Date.now() < deadline
				) {
					await Bun.sleep(5);
				}
				expect(
					primaryEcho,
					"exact primary echo and complete primary callback history",
				).toEqual([new TextEncoder().encode("facade-primary")]);
				expect(
					secondaryEcho,
					"exact secondary echo and complete secondary callback history",
				).toEqual([new TextEncoder().encode("facade-secondary")]);

				const primary = new WasmWebTransport(primarySession);
				const secondary = new WasmWebTransport(secondarySession);
				await withTimeout(
					Promise.all([primary.ready, secondary.ready]),
					5000,
					"facade.ready",
				);
				const stats = await primary.getStats();
				expect(
					stats.bytesSent - before.bytesSent,
					"bytesSent advances after both sessions are ready",
				).toBeGreaterThan(0);
				expect(
					stats.bytesSent - before.bytesSent,
					"bytesSent matches the relay delta",
				).toBe(wire.bytesSent - baseline.bytesSent);
				expect(
					stats.packetsSent - before.packetsSent,
					"packetsSent advances after both sessions are ready",
				).toBeGreaterThan(0);
				expect(
					stats.packetsSent - before.packetsSent,
					"packetsSent matches the relay delta",
				).toBe(wire.packetsSent - baseline.packetsSent);
				expect(
					stats.bytesReceived - before.bytesReceived,
					"bytesReceived advances after both sessions are ready",
				).toBeGreaterThan(0);
				expect(
					stats.bytesReceived - before.bytesReceived,
					"bytesReceived matches the relay delta",
				).toBe(wire.bytesReceived - baseline.bytesReceived);
				expect(
					stats.packetsReceived - before.packetsReceived,
					"packetsReceived advances after both sessions are ready",
				).toBeGreaterThan(0);
				expect(
					stats.packetsReceived - before.packetsReceived,
					"packetsReceived matches the relay delta",
				).toBe(wire.packetsReceived - baseline.packetsReceived);

				await expect(
					clientMgr.openSession(primarySession.conn),
				).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });

				secondary.close();
				primary.close();
			} finally {
				try {
					await clientManager?.close();
				} finally {
					await server.close();
				}
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"createUnifiedClient passes 0-RTT/QPACK WasmClientArgs through",
		async () => {
			const relay = new InMemoryRelay();
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				() => {},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ enable0Rtt: true, enableDynamicQpack: true },
			);
			const configs: unknown[] = [];
			const observed: WasmModule = {
				...wasm,
				wt_new_endpoint_with_options(json) {
					configs.push(JSON.parse(json));
					return wasm.wt_new_endpoint_with_options(json);
				},
			};
			const { transport, manager } = await createUnifiedClient({
				kind: "wasm",
				wasm: observed,
				udp: relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				authority: "localhost",
				addr: "127.0.0.1:5544",
				peerAddr: "127.0.0.1:4433",
				enable0Rtt: true,
				shareProcess0RttTicketStore: true,
				enableDynamicQpack: true,
			});
			try {
				await withTimeout(transport.ready, 5000, "unified.ready");
				expect(configs).toEqual([
					expect.objectContaining({
						isServer: false,
						enable0Rtt: true,
						shareProcess0RttTicketStore: true,
						qpackMaxTableCapacity: 4096,
						qpackBlockedStreams: 16,
					}),
				]);
			} finally {
				transport.close();
				await manager.close();
				await server.close();
			}
		},
	);
});
