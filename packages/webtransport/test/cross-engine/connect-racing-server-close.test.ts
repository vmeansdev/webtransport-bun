/**
 * Connects racing a native `server.close()`. Each one either completes or
 * fails promptly with the code its fate on the wire maps to, on both client
 * engines: `E_LIMIT_EXCEEDED` when the closing server refused it before
 * taking it on, `E_SESSION_CLOSED` when the server closed it during the
 * connect. Never `E_INTERNAL`, and never a wait for the handshake timeout
 * (a connect whose first packet only reaches a server already gone still
 * times out: nothing is left to answer it).
 */
import { describe, expect, test } from "bun:test";
import { connect, createServer } from "../../src/index.js";
import { connectWasm } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { sleep, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const HANDSHAKE_TIMEOUT_MS = 4000;
const PROMPT_MS = 2000;
const ALLOWED = new Set(["ok", "E_LIMIT_EXCEEDED", "E_SESSION_CLOSED"]);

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
	udps: { close(): unknown }[],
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
			udps.push(udp);
			const { manager } = await connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${port}`,
				{ certHashBase64: cert.hashBase64, limits },
			);
			await manager.close();
		}
		return { result: "ok", ms: performance.now() - started };
	} catch (err) {
		const code = (err as { code?: string }).code ?? String(err);
		return { result: code, ms: performance.now() - started };
	}
}

// A process's first connect takes long enough to start (a quarter of a
// second for native) that it would only reach a server already gone, which
// no server can answer: warm the client up first.
async function warmUp(engine: "native" | "wasm"): Promise<void> {
	if (!cert) throw new Error("wasm pkg unavailable");
	const warm = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: () => {},
	});
	const udps: { close(): unknown }[] = [];
	expect((await attempt(engine, warm.address.port, udps)).result).toBe("ok");
	for (const udp of udps) udp.close();
	await withTimeout(warm.close(), 5000, "warm-up server close");
}

describe.skipIf(!wasmAvailable)(
	"connects racing a native server.close()",
	() => {
		for (const engine of ["native", "wasm"] as const) {
			test(`${engine} clients fail promptly with a stable code`, async () => {
				if (!cert) throw new Error("wasm pkg unavailable");
				await warmUp(engine);
				const outcomes: Outcome[] = [];
				for (let run = 0; run < 6; run++) {
					const server = createServer({
						host: "127.0.0.1",
						port: 0,
						tls: { certPem: cert.certPem, keyPem: cert.keyPem },
						rateLimits: { handshakesPerSec: 10000, handshakesBurst: 10000 },
						onSession: () => {},
					});
					const udps: { close(): unknown }[] = [];
					const attempts: Promise<Outcome>[] = [];
					let closing: Promise<void> | undefined;
					for (let i = 0; i < 12; i++) {
						attempts.push(attempt(engine, server.address.port, udps));
						if (i === 3 + run) closing = server.close();
						await sleep(i % 3);
					}
					outcomes.push(
						...(await withTimeout(
							Promise.all(attempts),
							HANDSHAKE_TIMEOUT_MS + 3000,
							"racing connects",
						)),
					);
					await withTimeout(closing ?? server.close(), 5000, "server close");
					for (const udp of udps) {
						try {
							udp.close();
						} catch {}
					}
				}
				const unexpected = outcomes.filter((o) => !ALLOWED.has(o.result));
				const slow = outcomes.filter((o) => o.ms > PROMPT_MS);
				expect(unexpected).toEqual([]);
				expect(slow).toEqual([]);
			}, 60_000);
		}

		// The shutdown waits for a close the application made to a gone peer
		// before it closes the endpoint; connects arriving in that wait were
		// left queued, dropped unanswered at the close, and timed out.
		test("native clients arriving while shutdown waits are refused at once", async () => {
			if (!wasm || !cert) throw new Error("wasm pkg unavailable");
			await warmUp("native");
			const outcomes: Outcome[] = [];
			for (let run = 0; run < 3; run++) {
				const sessions: { close(info: object): void }[] = [];
				const server = createServer({
					host: "127.0.0.1",
					port: 0,
					tls: { certPem: cert.certPem, keyPem: cert.keyPem },
					rateLimits: { handshakesPerSec: 10000, handshakesBurst: 10000 },
					onSession: (s) => {
						sessions.push(s);
					},
				});
				const port = server.address.port;
				const gone = await BunUdpTransport.bind("127.0.0.1", 0);
				await withTimeout(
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
				);
				await withTimeout(
					(async () => {
						while (sessions.length === 0) await sleep(2);
					})(),
					5000,
					"server session",
				);
				gone.close();
				sessions[0]!.close({ code: 7, reason: "bye" });
				const closing = server.close();
				const attempts: Promise<Outcome>[] = [];
				for (let i = 0; i < 6; i++) {
					attempts.push(attempt("native", port, []));
					await sleep(3);
				}
				outcomes.push(
					...(await withTimeout(
						Promise.all(attempts),
						HANDSHAKE_TIMEOUT_MS + 3000,
						"connects during shutdown",
					)),
				);
				await withTimeout(closing, 5000, "server close");
			}
			expect(outcomes.filter((o) => !ALLOWED.has(o.result))).toEqual([]);
			expect(outcomes.filter((o) => o.ms > PROMPT_MS)).toEqual([]);
		}, 60_000);
	},
);
