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
	WebTransportError,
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
	limits: { idleTimeoutMs?: number; handshakeTimeoutMs?: number } = {},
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
			limits,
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
		limits,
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

type SessionOptions = {
	/** Pooling refuses pins, so a pooled connect trusts the cert as a CA. */
	allowPooling?: boolean;
	/** Set to a function that drops the client's socket without a close. */
	vanish?: { fn?: () => void };
};

async function openSession(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
	opts: SessionOptions = {},
): Promise<Closeable> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	if (engine === "native") {
		const session = await withTimeout(
			connect(
				`https://127.0.0.1:${port}`,
				opts.allowPooling
					? {
							allowPooling: true,
							tls: { caPem: cert.certPem, serverName: "localhost" },
						}
					: {
							serverCertificateHashes: [
								{
									algorithm: "sha-256",
									value: Buffer.from(cert.hashBase64, "base64"),
								},
							],
						},
			),
			WAIT_MS,
			"native connect",
		);
		cleanups.push(() => session.close());
		return session;
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	if (opts.vanish) opts.vanish.fn = () => udp.close?.();
	const { session, manager } = await withTimeout(
		connectWasm(
			wasm,
			udp,
			"localhost",
			"127.0.0.1:0",
			`127.0.0.1:${port}`,
			opts.allowPooling
				? { allowPooling: true, caPem: cert.certPem }
				: { certHashBase64: cert.hashBase64 },
		),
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
		if (!(error instanceof WebTransportError))
			throw new Error("expected typed IP admission refusal", { cause: error });
		return error.code;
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

async function closeAll(cleanups: (() => unknown)[]) {
	for (const cleanup of cleanups.reverse()) {
		try {
			await cleanup();
		} catch {}
	}
}

describe.skipIf(!wasmAvailable)(
	"a held session's per-IP slot is released",
	() => {
		for (const serverEngine of ["native", "wasm"] as const) {
			test(`when the idle timeout ends a vanished client's sessions (${serverEngine} server)`, async () => {
				const server = await startServer(serverEngine, {
					idleTimeoutMs: 3000,
					handshakeTimeoutMs: 3000,
				});
				const cleanups: (() => unknown)[] = [];
				try {
					const sockets = [{}, {}] as { fn?: () => void }[];
					for (const vanish of sockets)
						await openSession("wasm", server.port, cleanups, { vanish });
					await sleep(BUCKET_REFILL_MS);
					expect(await connectError("wasm", server.port, cleanups)).toBe(
						"E_RATE_LIMITED",
					);
					for (const vanish of sockets) vanish.fn?.();
					await waitFor(
						() => server.metrics().sessionsActive,
						(active) => active === 0,
						WAIT_MS,
						20,
						"idle sessions ended",
					);
					await sleep(BUCKET_REFILL_MS);
					await openSession("wasm", server.port, cleanups);
					await openSession("wasm", server.port, cleanups);
					expect(server.metrics().sessionsActive).toBe(2);
				} finally {
					await closeAll(cleanups);
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			}, 20_000);
		}

		for (const [client, serverEngine] of PAIRS) {
			test(`when pooled sessions close and their connection lingers (${client} client -> ${serverEngine} server)`, async () => {
				const server = await startServer(serverEngine);
				const cleanups: (() => unknown)[] = [];
				try {
					const pooled = [
						await openSession(client, server.port, cleanups, {
							allowPooling: true,
						}),
						await openSession(client, server.port, cleanups, {
							allowPooling: true,
						}),
					];
					expect(server.metrics().sessionsActive).toBe(2);
					for (const session of pooled) session.close();
					await waitFor(
						() => server.metrics().sessionsActive,
						(active) => active === 0,
						WAIT_MS,
						20,
						"pooled sessions released",
					);
					await sleep(BUCKET_REFILL_MS);
					await openSession(client, server.port, cleanups);
					await openSession(client, server.port, cleanups);
					expect(server.metrics()).toMatchObject({
						sessionsActive: 2,
						rateLimitedCount: 0,
					});
				} finally {
					await closeAll(cleanups);
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			}, 20_000);
		}
	},
);
