/**
 * `rateLimits.handshakesBurst` also caps the sessions one IP may hold open at
 * once, on both server engines and for every client engine: past the cap a
 * connect fails with E_RATE_LIMITED even with handshake tokens to spare, the
 * refusal counts in `rateLimitedCount`, and closing the held sessions frees
 * their slots for a new connect.
 */
import { describe, expect, test } from "bun:test";
import {
	connect,
	createServer as createNativeServer,
} from "../../src/index.js";
import { connectWasm } from "../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { sleep, waitFor, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Closeable = { close(): unknown };
type Metrics = { sessionsActive: number; rateLimitedCount: number };

const WAIT_MS = 5000;
// Two tokens at two per second: the bucket is full again after one second.
const RATE_LIMITS = { handshakesPerSec: 2, handshakesBurst: 2 };
const BUCKET_REFILL_MS = 1100;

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

async function startServer(
	engine: Engine,
): Promise<{ port: number; metrics(): Metrics; close(): Promise<void> }> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	const onSession = () => {};
	if (engine === "native") {
		const server = createNativeServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			rateLimits: RATE_LIMITS,
			onSession,
		});
		return {
			port: server.address.port,
			metrics: () => server.metricsSnapshot(),
			close: () => server.close(),
		};
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const server = await createWasmServer({
		host: "127.0.0.1",
		port: udp.localPort as number,
		tls,
		rateLimits: RATE_LIMITS,
		wasm,
		bind: async () => udp,
		onSession,
	});
	return {
		port: udp.localPort as number,
		metrics: () => server.metricsSnapshot(),
		close: () => server.close(),
	};
}

async function openSession(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
): Promise<Closeable> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	if (engine === "native") {
		const session = await withTimeout(
			connect(`https://127.0.0.1:${port}`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
			}),
			WAIT_MS,
			"native connect",
		);
		cleanups.push(() => session.close());
		return session;
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
		}),
		WAIT_MS,
		"wasm connect",
	);
	cleanups.push(() => manager.close());
	return session;
}

async function connectError(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
): Promise<string> {
	try {
		await openSession(engine, port, cleanups);
		return "connected";
	} catch (error) {
		return String((error as { code?: unknown }).code ?? error);
	}
}

const PAIRS: [Engine, Engine][] = [
	["native", "native"],
	["native", "wasm"],
	["wasm", "native"],
	["wasm", "wasm"],
];

describe.skipIf(!wasmAvailable)(
	"open sessions per IP are capped at handshakesBurst",
	() => {
		for (const [client, serverEngine] of PAIRS) {
			test(`${client} client -> ${serverEngine} server`, async () => {
				const server = await startServer(serverEngine);
				const cleanups: (() => unknown)[] = [];
				try {
					const held = [
						await openSession(client, server.port, cleanups),
						await openSession(client, server.port, cleanups),
					];
					await sleep(BUCKET_REFILL_MS);

					expect(await connectError(client, server.port, cleanups)).toBe(
						"E_RATE_LIMITED",
					);
					expect(server.metrics()).toMatchObject({
						sessionsActive: 2,
						rateLimitedCount: 1,
					});

					for (const session of held) session.close();
					await waitFor(
						() => server.metrics().sessionsActive,
						(active) => active === 0,
						WAIT_MS,
						20,
						"held sessions released",
					);
					// One handshake token is left, and the held slots are free again.
					await openSession(client, server.port, cleanups);
					expect(server.metrics().rateLimitedCount).toBe(1);
				} finally {
					for (const cleanup of cleanups.reverse()) {
						try {
							await cleanup();
						} catch {}
					}
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			}, 20_000);
		}
	},
);
