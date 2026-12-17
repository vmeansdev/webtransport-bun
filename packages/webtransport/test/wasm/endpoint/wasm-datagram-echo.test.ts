import { describe, expect, test } from "bun:test";
import { WasmEndpoint } from "../../../src/wasm/endpoint/endpoint.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// Soft-skip when pkg is absent (local `bun test packages/`). With
// WEBTRANSPORT_REQUIRE_WASM=1 the helper throws at import time instead.
const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

function assertReleased(endpoint: WasmEndpoint) {
	expect(
		JSON.parse(endpoint.governorSnapshot()),
		"datagram host reservations released",
	).toMatchObject({ hostTokensActive: 0, queuedBytesGlobal: 0 });
}

describe("wasm WebTransport backend (P1)", () => {
	test.skipIf(!wasmAvailable)(
		"establishes a session and echoes a datagram",
		async () => {
			const relay = new InMemoryRelay();

			let serverEstablished = false;
			const server = WasmEndpoint.create(
				wasm,
				relay.a,
				true,
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{
					onEstablished: () => {
						serverEstablished = true;
					},
					onDatagram: (conn, sessionId, data, token) => {
						server.sendDatagram(conn, sessionId, data);
						if (token) server.releaseHostReservation(token);
					},
				},
			);

			const received: Uint8Array[] = [];
			let clientEstablished = false;
			let clientSessionId = 0n;
			const client = WasmEndpoint.create(
				wasm,
				relay.b,
				false,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				{
					onEstablished: (_conn, sessionId) => {
						clientEstablished = true;
						clientSessionId = sessionId;
					},
					onDatagram: (_conn, _sessionId, data, token) => {
						received.push(data.slice());
						if (token) client.releaseHostReservation(token);
					},
				},
			);

			try {
				const conn = client.connect("localhost");

				const deadline = Date.now() + 3000;
				while (
					!(serverEstablished && clientEstablished) &&
					Date.now() < deadline
				) {
					await Bun.sleep(5);
				}
				expect(serverEstablished).toBe(true);
				expect(clientEstablished).toBe(true);

				client.sendDatagram(
					conn,
					clientSessionId,
					new TextEncoder().encode("ping"),
				);

				const echoDeadline = Date.now() + 3000;
				while (!received.length && Date.now() < echoDeadline) {
					await Bun.sleep(5);
				}
				expect(received, "exact ping bytes").toEqual([
					new TextEncoder().encode("ping"),
				]);
				assertReleased(server);
				assertReleased(client);
			} finally {
				client.close();
				server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"routes two clients through one server with datagram isolation",
		async () => {
			const relay = new InMemoryRelay();
			const sAddr = { address: "127.0.0.1", port: 443 };
			const aAddr = { address: "127.0.0.1", port: 1001 };
			const bAddr = { address: "127.0.0.1", port: 1002 };

			const server = WasmEndpoint.create(
				wasm,
				relay.endpoint(sAddr),
				true,
				"127.0.0.1:443",
				"127.0.0.1:1001",
				{
					onDatagram: (conn, sessionId, data, token) => {
						server.sendDatagram(conn, sessionId, data);
						if (token) server.releaseHostReservation(token);
					},
				},
			);

			const aEcho: Uint8Array[] = [];
			const bEcho: Uint8Array[] = [];
			let aEst = false;
			let bEst = false;
			let aSessionId = 0n;
			let bSessionId = 0n;
			const clientA = WasmEndpoint.create(
				wasm,
				relay.endpoint(aAddr),
				false,
				"127.0.0.1:1001",
				"127.0.0.1:443",
				{
					onEstablished: (_c, sessionId) => {
						aEst = true;
						aSessionId = sessionId;
					},
					onDatagram: (_c, _sid, d, token) => {
						aEcho.push(d.slice());
						if (token) clientA.releaseHostReservation(token);
					},
				},
			);
			const clientB = WasmEndpoint.create(
				wasm,
				relay.endpoint(bAddr),
				false,
				"127.0.0.1:1002",
				"127.0.0.1:443",
				{
					onEstablished: (_c, sessionId) => {
						bEst = true;
						bSessionId = sessionId;
					},
					onDatagram: (_c, _sid, d, token) => {
						bEcho.push(d.slice());
						if (token) clientB.releaseHostReservation(token);
					},
				},
			);

			try {
				const connA = clientA.connect("localhost");
				const connB = clientB.connect("localhost");

				let dl = Date.now() + 3000;
				while (!(aEst && bEst) && Date.now() < dl) await Bun.sleep(5);
				expect(aEst).toBe(true);
				expect(bEst).toBe(true);

				clientA.sendDatagram(
					connA,
					aSessionId,
					new TextEncoder().encode("alpha-payload"),
				);
				clientB.sendDatagram(
					connB,
					bSessionId,
					new TextEncoder().encode("bravo-payload"),
				);

				dl = Date.now() + 3000;
				while ((aEcho.length === 0 || bEcho.length === 0) && Date.now() < dl)
					await Bun.sleep(5);

				// Keep every delivery so a correctly routed echo cannot mask a leak.
				expect(aEcho).toEqual([new TextEncoder().encode("alpha-payload")]);
				expect(bEcho).toEqual([new TextEncoder().encode("bravo-payload")]);

				assertReleased(server);
				assertReleased(clientA);
				assertReleased(clientB);
			} finally {
				clientA.close();
				clientB.close();
				server.close();
			}
		},
	);
});
