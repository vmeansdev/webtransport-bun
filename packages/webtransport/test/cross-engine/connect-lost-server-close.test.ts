/**
 * A closed server keeps answering a peer that missed its close. Here a client
 * loses everything the server sent before `server.close()` resolved, the close
 * included, so only an answer after that can end its connect before the
 * handshake timeout. The same holds for a client that was already connected,
 * which would otherwise notice only at its idle timeout.
 */
import { describe, expect, test } from "bun:test";
import { connect, createServer, WebTransportError } from "../../src/index.js";
import { connectWasm } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const HANDSHAKE_TIMEOUT_MS = 6000;
const REFUSALS = ["E_LIMIT_EXCEEDED", "E_SESSION_CLOSED"];
/**
 * How long the server's flight is lost before the close starts. The client
 * probes about 1 s and 3 s after it dialed, and the server's closing period
 * lasts about 3 s: without this head start the second probe would land right
 * at its end.
 */
const HEAD_START_MS = 500;

const wasm = wasmAvailable ? await loadWasmModule() : null;
const cert = wasm
	? (JSON.parse(
			wasm.wt_generate_cert(
				"localhost",
				14,
				Math.floor(Date.now() / 1000) - 60,
			),
		) as { certPem: string; keyPem: string; hashBase64: string })
	: null;

/**
 * One client's path to the server, `oneWayMs` long. Drops what the server
 * sends while lossy, which it is from the start unless `healed`.
 */
async function lossyPath(
	serverPort: number,
	{ oneWayMs = 0, healed = false } = {},
) {
	const serverSpoke = Promise.withResolvers<void>();
	let clientPort = 0;
	const send = (data: Uint8Array, port: number) => {
		try {
			socket.send(data, port, "127.0.0.1");
		} catch {
			// The port is gone; a real path loses the packet too.
		}
	};
	const forward = (data: Uint8Array, port: number) => {
		if (oneWayMs === 0) send(data, port);
		else setTimeout(send, oneWayMs, Buffer.from(data), port);
	};
	const socket = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_, data, sourcePort) {
				if (sourcePort !== serverPort) {
					clientPort = sourcePort;
					forward(data, serverPort);
				} else if (healed) {
					forward(data, clientPort);
				} else {
					serverSpoke.resolve();
				}
			},
			error() {},
		},
	});
	return {
		port: socket.port,
		serverSpoke: serverSpoke.promise,
		heal: () => {
			healed = true;
		},
		lose: () => {
			healed = false;
		},
		close: () => socket.close(),
	};
}

async function dial(engine: "native" | "wasm", port: number): Promise<string> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const limits = { handshakeTimeoutMs: HANDSHAKE_TIMEOUT_MS };
	const udp =
		engine === "wasm" ? await BunUdpTransport.bind("127.0.0.1", 0) : undefined;
	try {
		if (udp) {
			const { manager } = await connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${port}`,
				{ certHashBase64: cert.hashBase64, limits },
			);
			await manager.close();
		} else {
			const value = Buffer.from(cert.hashBase64, "base64");
			const session = await connect(`https://127.0.0.1:${port}/`, {
				serverCertificateHashes: [{ algorithm: "sha-256", value }],
				limits,
			});
			session.close();
		}
		return "connected";
	} catch (error) {
		return error instanceof WebTransportError
			? error.code
			: `untyped rejection: ${String(error)}`;
	} finally {
		udp?.close();
	}
}

describe.skipIf(!wasmAvailable)("a client that lost the server's close", () => {
	for (const engine of ["native", "wasm"] as const) {
		test(`${engine} connect is refused, not left to its timeout`, async () => {
			if (!cert) throw new Error("wasm pkg unavailable");
			const server = createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: () => {},
			});
			const path = await lossyPath(server.address.port);
			try {
				const outcome = dial(engine, path.port);
				await withTimeout(path.serverSpoke, 2000, "server handshake flight");
				await Bun.sleep(HEAD_START_MS);
				expect(server.metricsSnapshot().handshakesInFlight).toBe(1);
				await withTimeout(server.close(), 5000, "server close");
				path.heal();
				expect(REFUSALS).toContain(
					await withTimeout(outcome, HANDSHAKE_TIMEOUT_MS + 2000, "connect"),
				);
			} finally {
				path.close();
				await withTimeout(server.close(), 5000, "server cleanup");
			}
		}, 20_000);
	}

	test("a connected native client hears it too, not its idle timeout", async () => {
		if (!cert) throw new Error("wasm pkg unavailable");
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: () => {},
		});
		const path = await lossyPath(server.address.port, {
			oneWayMs: 300,
			healed: true,
		});
		let ping: ReturnType<typeof setInterval> | undefined;
		try {
			const value = Buffer.from(cert.hashBase64, "base64");
			const session = await withTimeout(
				connect(`https://127.0.0.1:${path.port}/`, {
					serverCertificateHashes: [{ algorithm: "sha-256", value }],
					limits: { idleTimeoutMs: 15_000 },
				}),
				10_000,
				"connect",
			);
			// Only a packet from the client makes a closed server repeat its close.
			ping = setInterval(() => {
				session.sendDatagram(new Uint8Array(20)).catch(() => {});
			}, 50);
			path.lose();
			await withTimeout(server.close(), 5000, "server close");
			path.heal();
			expect(await withTimeout(session.closed, 5000, "session end")).toEqual({
				code: 3993,
				reason: "E_SERVER_CLOSING",
			});
		} finally {
			clearInterval(ping);
			path.close();
			await withTimeout(server.close(), 5000, "server cleanup");
		}
	}, 30_000);
});
