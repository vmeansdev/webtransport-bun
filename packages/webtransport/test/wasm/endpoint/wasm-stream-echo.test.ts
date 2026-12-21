import { describe, expect, test } from "bun:test";
import {
	WasmEndpoint,
	type WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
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

async function pair(
	serverEvents: WasmSessionEvents,
	clientEvents: WasmSessionEvents,
): Promise<{ server: WasmEndpoint; client: WasmEndpoint; conn: number }> {
	const relay = new InMemoryRelay();
	let serverEstablished = false;
	let clientEstablished = false;
	const server = WasmEndpoint.create(
		wasm,
		relay.a,
		true,
		"127.0.0.1:4433",
		"127.0.0.1:5544",
		{ ...serverEvents, onEstablished: () => (serverEstablished = true) },
	);
	const client = WasmEndpoint.create(
		wasm,
		relay.b,
		false,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		{ ...clientEvents, onEstablished: () => (clientEstablished = true) },
	);
	try {
		const conn = client.connect("localhost");
		const deadline = Date.now() + 3000;
		while (!(serverEstablished && clientEstablished) && Date.now() < deadline) {
			await Bun.sleep(5);
		}
		expect(serverEstablished && clientEstablished).toBe(true);
		return { server, client, conn };
	} catch (error) {
		client.close();
		server.close();
		throw error;
	}
}

describe("wasm WebTransport streams (P2)", () => {
	test.skipIf(!wasmAvailable)("bidi stream echo", async () => {
		const echo: Uint8Array[] = [];
		let fin = false;
		let serverRef: WasmEndpoint | null = null;
		let clientRef: WasmEndpoint | null = null;
		const { server, client, conn } = await pair(
			{
				// A peer stream opens paused until the host takes it.
				onStreamOpened: (_conn, _session, stream) =>
					serverRef?.streamResume(stream),
				onStreamData: (_conn, stream, data, isFin, token) => {
					if (data.length > 0) serverRef?.streamWrite(stream, data);
					if (token) serverRef?.releaseHostReservation(token);
					if (isFin) serverRef?.streamFinish(stream);
				},
			},
			{
				onStreamOpened: (_conn, _session, stream) =>
					clientRef?.streamResume(stream),
				onStreamData: (_conn, _stream, data, isFin, token) => {
					if (data.length > 0) echo.push(data.slice());
					if (token) clientRef?.releaseHostReservation(token);
					if (isFin) fin = true;
				},
			},
		);
		serverRef = server;
		clientRef = client;

		try {
			const stream = client.openStream(conn, 0n, true);
			expect(stream).toBeGreaterThan(0);
			for (const text of ["hello-", "bidi"]) {
				const chunk = new TextEncoder().encode(text);
				expect(client.streamWrite(stream, chunk)).toBe(chunk.byteLength);
			}
			client.streamFinish(stream);
			const deadline = Date.now() + 3000;
			while (!fin && Date.now() < deadline) await Bun.sleep(5);
			expect(fin).toBe(true);
			expect(Buffer.concat(echo)).toEqual(Buffer.from("hello-bidi"));
			for (const endpoint of [server, client]) {
				expect(
					JSON.parse(endpoint.governorSnapshot()),
					"stream host reservations released",
				).toMatchObject({ hostTokensActive: 0, queuedBytesGlobal: 0 });
			}
		} finally {
			client.close();
			server.close();
		}
	});

	test.skipIf(!wasmAvailable)("uni stream one-way with FIN", async () => {
		const chunks: Uint8Array[] = [];
		let fin = false;
		let serverRef: WasmEndpoint | null = null;
		const { server, client, conn } = await pair(
			{
				onStreamOpened: (_conn, _session, stream) =>
					serverRef?.streamResume(stream),
				onStreamData: (_conn, _stream, data, isFin, token) => {
					if (data.length > 0) chunks.push(data.slice());
					if (token) serverRef?.releaseHostReservation(token);
					if (isFin) fin = true;
				},
			},
			{},
		);
		serverRef = server;

		try {
			const stream = client.openStream(conn, 0n, false);
			expect(stream).toBeGreaterThan(0);
			expect(
				client.streamWrite(stream, new TextEncoder().encode("uni-msg")),
			).toBe(7);
			client.streamFinish(stream);

			const deadline = Date.now() + 3000;
			while (!fin && Date.now() < deadline) await Bun.sleep(5);
			expect(fin).toBe(true);
			const joined = Buffer.concat(chunks.map((c) => Buffer.from(c)));
			expect(joined).toEqual(Buffer.from("uni-msg"));
			for (const endpoint of [server, client]) {
				expect(
					JSON.parse(endpoint.governorSnapshot()),
					"stream host reservations released",
				).toMatchObject({ hostTokensActive: 0, queuedBytesGlobal: 0 });
			}
		} finally {
			client.close();
			server.close();
		}
	});
});
