/**
 * A native server that has received a client's handshake must answer during
 * shutdown. The separate silent-peer controls exercise the handshake deadline
 * for a client with no responding WebTransport listener.
 */
import { describe, expect, test } from "bun:test";
import { connect, createServer, WebTransportError } from "../../src/index.js";
import { connectWasm } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const HANDSHAKE_TIMEOUT_MS = 4000;
const PROMPT_MS = 2000;
const REFUSALS = ["E_LIMIT_EXCEEDED", "E_SESSION_CLOSED"];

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

type Outcome = { result: string; ms: number };

async function attempt(
	engine: "native" | "wasm",
	port: number,
): Promise<Outcome> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const started = performance.now();
	const limits = { handshakeTimeoutMs: HANDSHAKE_TIMEOUT_MS };
	try {
		if (engine === "native") {
			const session = await connect(`https://127.0.0.1:${port}/`, {
				serverCertificateHashes: [
					{
						algorithm: "sha-256",
						value: Buffer.from(cert.hashBase64, "base64"),
					},
				],
				limits,
			});
			session.close();
		} else {
			const udp = await BunUdpTransport.bind("127.0.0.1", 0);
			try {
				const { manager } = await connectWasm(
					wasm,
					udp,
					"localhost",
					"127.0.0.1:0",
					`127.0.0.1:${port}`,
					{ certHashBase64: cert.hashBase64, limits },
				);
				await manager.close();
			} finally {
				udp.close();
			}
		}
		return { result: "ok", ms: performance.now() - started };
	} catch (err) {
		const code =
			err instanceof WebTransportError
				? err.code
				: `untyped rejection: ${String(err)}`;
		return { result: code, ms: performance.now() - started };
	}
}

// A live listener should accept the same client and certificate.
async function warmUp(engine: "native" | "wasm"): Promise<void> {
	if (!cert) throw new Error("wasm pkg unavailable");
	const warm = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: () => {},
	});
	try {
		expect((await attempt(engine, warm.address.port)).result).toBe("ok");
	} finally {
		await withTimeout(warm.close(), 5000, "warm-up server close");
	}
}

// One loopback socket per client lets the test observe a packet in the named
// direction before forwarding it. Both endpoints still exchange their own
// QUIC packets. Buffered packets resume in order when the test releases them.
async function holdHandshakeFlight(
	serverPort: number,
	sender: "server" | "client",
) {
	const observed = Promise.withResolvers<void>();
	let clientPort = 0;
	let pending: Uint8Array[] | undefined = [];
	const socket = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(socket, data, sourcePort) {
				const fromServer = sourcePort === serverPort;
				if (!fromServer) clientPort = sourcePort;
				if (pending && fromServer === (sender === "server")) {
					pending.push(Uint8Array.from(data));
					observed.resolve();
				} else {
					socket.send(data, fromServer ? clientPort : serverPort, "127.0.0.1");
				}
			},
		},
	});
	return {
		port: socket.port,
		observed: observed.promise,
		release() {
			const destination = sender === "server" ? clientPort : serverPort;
			for (const data of pending ?? [])
				socket.send(data, destination, "127.0.0.1");
			pending = undefined;
		},
		close: () => socket.close(),
	};
}

async function raceDials(
	engine: "native" | "wasm",
	serverPort: number,
	sender: "server" | "client",
	count: number,
	startShutdown: () => Promise<void> | void,
): Promise<Outcome[]> {
	const routes: Awaited<ReturnType<typeof holdHandshakeFlight>>[] = [];
	const attempts: Promise<Outcome>[] = [];
	try {
		for (let i = 0; i < count; i++) {
			const route = await holdHandshakeFlight(serverPort, sender);
			routes.push(route);
			attempts.push(attempt(engine, route.port));
		}
		await withTimeout(
			Promise.all(routes.map((r) => r.observed)),
			PROMPT_MS,
			`each ${sender} handshake flight`,
		);
		return await withTimeout(
			(async () => {
				await startShutdown();
				for (const route of routes) route.release();
				return Promise.all(attempts);
			})(),
			PROMPT_MS,
			"shutdown and racing client results",
		);
	} finally {
		for (const route of routes) route.close();
		await withTimeout(
			Promise.all(attempts),
			HANDSHAKE_TIMEOUT_MS + 2000,
			"racing client cleanup",
		);
	}
}

describe.skipIf(!wasmAvailable)(
	"connects racing a native server.close()",
	() => {
		for (const engine of ["native", "wasm"] as const) {
			test(`${engine} clients already in flight receive a prompt shutdown`, async () => {
				if (!cert) throw new Error("wasm pkg unavailable");
				await warmUp(engine);
				const server = createServer({
					host: "127.0.0.1",
					port: 0,
					tls: { certPem: cert.certPem, keyPem: cert.keyPem },
					onSession: () => {},
				});
				try {
					const count = 3;
					const outcomes = await raceDials(
						engine,
						server.address.port,
						"server",
						count,
						() => {
							const snapshot = server.metricsSnapshot();
							expect(snapshot.handshakesInFlight).toBe(count);
							expect(snapshot.sessionsActive).toBe(0);
							return server.close();
						},
					);
					for (const outcome of outcomes)
						expect(REFUSALS).toContain(outcome.result);
				} finally {
					await withTimeout(server.close(), 5000, "server cleanup");
				}
			}, 15_000);

			test(`${engine} times out when a peer never answers the handshake`, async () => {
				const firstPacket = Promise.withResolvers<void>();
				const silent = await Bun.udpSocket({
					hostname: "127.0.0.1",
					port: 0,
					socket: {
						data() {
							firstPacket.resolve();
						},
					},
				});
				try {
					const dial = attempt(engine, silent.port);
					await withTimeout(
						firstPacket.promise,
						PROMPT_MS,
						"initial packet at silent peer",
					);
					const outcome = await withTimeout(
						dial,
						HANDSHAKE_TIMEOUT_MS + 2000,
						"silent peer timeout",
					);
					expect(outcome.result).toBe("E_HANDSHAKE_TIMEOUT");
					expect(outcome.ms).toBeGreaterThanOrEqual(HANDSHAKE_TIMEOUT_MS - 50);
				} finally {
					silent.close();
				}
			}, 10_000);
		}

		// The shutdown waits for a close the application made to a gone peer
		// before it closes the endpoint; connects arriving in that wait were
		// left queued, dropped unanswered at the close, and timed out.
		test("native clients arriving while shutdown waits are refused at once", async () => {
			if (!wasm || !cert) throw new Error("wasm pkg unavailable");
			await warmUp("native");
			for (let run = 0; run < 3; run++) {
				const accepted = Promise.withResolvers<{
					close(info: { code: number; reason: string }): void;
				}>();
				const server = createServer({
					host: "127.0.0.1",
					port: 0,
					tls: { certPem: cert.certPem, keyPem: cert.keyPem },
					onSession: (session) => accepted.resolve(session),
				});
				const gone = await BunUdpTransport.bind("127.0.0.1", 0);
				let closing: Promise<void> | undefined;
				let manager:
					| Awaited<ReturnType<typeof connectWasm>>["manager"]
					| undefined;
				try {
					const port = server.address.port;
					({ manager } = await withTimeout(
						connectWasm(
							wasm,
							gone,
							"localhost",
							"127.0.0.1:0",
							`127.0.0.1:${port}`,
							{
								certHashBase64: cert.hashBase64,
							},
						),
						5000,
						"wasm client connect",
					));
					const session = await withTimeout(
						accepted.promise,
						5000,
						"server session",
					);
					const outcomes = await raceDials("native", port, "client", 6, () => {
						gone.close();
						session.close({ code: 7, reason: "bye" });
						// Release the already-sent client packets during the pending close flush.
						closing = server.close();
						closing.catch(() => undefined);
					});
					expect(outcomes.some((o) => REFUSALS.includes(o.result))).toBe(true);
					for (const outcome of outcomes)
						expect(["ok", ...REFUSALS]).toContain(outcome.result);
				} finally {
					gone.close();
					try {
						await withTimeout(closing ?? server.close(), 5000, "server close");
					} finally {
						if (manager)
							await withTimeout(manager.close(), 5000, "gone client cleanup");
					}
				}
			}
		}, 60_000);
	},
);
