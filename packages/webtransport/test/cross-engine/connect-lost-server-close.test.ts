/**
 * A closed server keeps answering a peer that missed its close. Here a client
 * loses everything the server sent before `server.close()` resolved, the close
 * included, so only an answer after that can end its connect before the
 * handshake timeout.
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

/** One client's path to the server. Drops what the server sends until `heal`. */
async function lossyPath(serverPort: number) {
	const serverSpoke = Promise.withResolvers<void>();
	let clientPort = 0;
	let healed = false;
	const forward = (data: Uint8Array, port: number) => {
		try {
			socket.send(data, port, "127.0.0.1");
		} catch {
			// The port is gone; a real path loses the packet too.
		}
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
});
