/**
 * An `onSession` callback that throws or rejects ends that one session with a
 * fixed close pair on both engines, through the root servers and `/portable`,
 * for all four client × server pairs. The exception text goes to the server's
 * `log` callback only, never on the wire, and the server keeps serving.
 */
import { describe, expect, spyOn, test } from "bun:test";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { onSessionFailureEvent } from "../../src/shared/onsession-failure.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { waitFor, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Surface = "root" | "portable";
type Failure = "throw" | "reject";
type CloseInfo = { code?: number; reason?: string };
type ServerSession = {
	readonly id: string;
	readonly peer: { ip: string; port: number };
	closed: Promise<CloseInfo>;
	close(info?: CloseInfo): void;
};
type LogEvent = { level?: string; msg?: string; [key: string]: unknown };

const WAIT_MS = 5000;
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
	surface: Surface,
	onSession: (s: ServerSession) => void | Promise<void>,
	log?: (event: LogEvent) => void,
): Promise<{ port: number; close(): Promise<void> }> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	if (engine === "native") {
		const opts = { host: "127.0.0.1", port: 0, tls, onSession, log };
		const server =
			surface === "root"
				? createNativeRootServer(opts)
				: await createPortableServer({ ...opts, backend: "native" });
		return { port: server.address.port, close: () => server.close() };
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = udp.localPort as number;
	const server =
		surface === "root"
			? await createWasmRootServer({
					host: "127.0.0.1",
					port,
					tls,
					wasm,
					bind: async () => udp,
					onSession,
					log,
				})
			: await createPortableServer({
					host: "127.0.0.1",
					port,
					backend: "wasm",
					tls,
					wasmModule: wasm,
					wasmBind: async () => udp,
					onSession,
					log,
				});
	return { port, close: () => server.close() };
}

async function openClient(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
	awaitReady = true,
): Promise<WebTransport | WasmWebTransport> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	if (engine === "native") {
		const wt = new WebTransport(`https://127.0.0.1:${port}`, {
			serverCertificateHashes: [
				{ algorithm: "sha-256", value: Buffer.from(cert.hashBase64, "base64") },
			],
		});
		cleanups.push(() => wt.close());
		if (awaitReady) await withTimeout(wt.ready, WAIT_MS, "native client ready");
		return wt;
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
		}),
		WAIT_MS,
		"wasm client connect",
	);
	cleanups.push(() => manager.close());
	const wt = new WasmWebTransport(session);
	if (awaitReady) await withTimeout(wt.ready, WAIT_MS, "wasm client ready");
	return wt;
}

function settle<T>(promise: Promise<T>, label: string) {
	return withTimeout(
		promise.then(
			(value) => ({ ok: true as const, value }),
			(error: unknown) => ({ ok: false as const, error }),
		),
		WAIT_MS,
		label,
	);
}

const SECRET = "boom-secret-7f3a";
// Keep the original rejection: Error.message, stack and cause need not be
// enumerable. The two peer promises can also resolve with ordinary records.
function exposesSecret(value: unknown, seen = new Set<object>()): boolean {
	if (typeof value !== "object" || value === null)
		return String(value).includes(SECRET);
	if (seen.has(value)) return false;
	seen.add(value);
	return Reflect.ownKeys(value).some(
		(key) =>
			String(key).includes(SECRET) ||
			exposesSecret(Reflect.get(value, key), seen),
	);
}

test("peer disclosure probe inspects hidden error fields and nested causes", async () => {
	const error = new Error("public", { cause: new Error("safe") });
	Object.defineProperty(error, "cycle", { value: error });
	expect(exposesSecret(error)).toBe(false);
	error.stack = SECRET;
	expect(exposesSecret(error)).toBe(true);
	error.stack = "safe stack";
	error.cause = new Error(SECRET);
	expect(exposesSecret(await settle(Promise.reject(error), "peer error"))).toBe(
		true,
	);
	const result = Object.defineProperty({ closeCode: 0 }, Symbol("detail"), {
		value: SECRET,
	});
	expect(
		exposesSecret(await settle(Promise.resolve(result), "peer close")),
	).toBe(true);
});

const ENGINES: Engine[] = ["native", "wasm"];
const SURFACES: Surface[] = ["root", "portable"];
const FAILURES: Failure[] = ["throw", "reject"];

describe.skipIf(!wasmAvailable)("onSession failure", () => {
	for (const surface of SURFACES) {
		for (const serverEngine of ENGINES) {
			for (const clientEngine of ENGINES) {
				for (const failure of FAILURES) {
					test(`${surface}: ${clientEngine} client → ${serverEngine} server, onSession ${failure === "throw" ? "throws" : "rejects"}`, async () => {
						const logs: LogEvent[] = [];
						let failed!: Pick<ServerSession, "id" | "peer">;
						const sessions: ServerSession[] = [];
						const onSession = (s: ServerSession) => {
							sessions.push(s);
							if (sessions.length > 1) return;
							failed = { id: s.id, peer: { ...s.peer } };
							const err = new Error(SECRET);
							if (failure === "throw") throw err;
							return Promise.reject(err);
						};
						const server = await startServer(
							serverEngine,
							surface,
							onSession,
							(e) => logs.push(e),
						);
						const cleanups: (() => unknown)[] = [];
						try {
							const first = await openClient(
								clientEngine,
								server.port,
								cleanups,
								false,
							);
							const ready = await settle(first.ready, "peer ready");
							const closed = await settle(first.closed, "peer closed");
							expect(exposesSecret({ ready, closed })).toBe(false);
							expect(ready.ok).toBe(true);
							expect(closed).toEqual({
								ok: true,
								value: {
									closeCode: 0,
									reason: "E_INTERNAL",
								},
							});

							const own = await withTimeout(
								sessions[0]!.closed,
								WAIT_MS,
								"failing session closed",
							);
							expect({ code: own.code, reason: own.reason }).toEqual({
								code: 0,
								reason: "E_INTERNAL",
							});

							const errors = logs.filter(
								(e) => e.level === "error" && String(e.msg).includes(SECRET),
							);
							expect(errors).toHaveLength(1);
							if (serverEngine === "wasm" || surface === "portable") {
								expect(errors[0]?.type, "failure log event type").toBe(
									serverEngine === "wasm" ? "session_callback_failed" : "log",
								);
							}
							expect(failed.peer.port).toBeGreaterThan(0);
							expect(errors[0]).toMatchObject({
								sessionId: failed.id,
								peerIp: failed.peer.ip,
								peerPort: failed.peer.port,
							});
							expect(errors[0]?.msg).toBe(
								`E_INTERNAL: onSession callback ${failure === "throw" ? "threw" : "rejected"}: ${SECRET}`,
							);

							const second = await openClient(
								clientEngine,
								server.port,
								cleanups,
							);
							await waitFor(
								() => sessions.length,
								(n) => n === 2,
								WAIT_MS,
								5,
								"second session accepted",
							);
							sessions[1]!.close({ code: 7, reason: "bye" });
							const secondClosed = await withTimeout(
								second.closed,
								WAIT_MS,
								"second session closed",
							);
							expect(secondClosed).toEqual({ closeCode: 7, reason: "bye" });
						} finally {
							for (const c of cleanups.reverse()) {
								try {
									await c();
								} catch {}
							}
							await withTimeout(server.close(), WAIT_MS, "server close");
						}
					}, 20000);
				}
			}
		}
	}

	for (const engine of ENGINES) {
		test(`${engine} server without a log callback prints the failure instead of dropping it`, async () => {
			const printed: string[] = [];
			const spy = spyOn(console, "error").mockImplementation((...args) => {
				printed.push(args.map(String).join(" "));
			});
			const failing: ServerSession[] = [];
			const server = await startServer(engine, "root", (s) => {
				failing.push(s);
				throw new Error(SECRET);
			});
			const cleanups: (() => unknown)[] = [];
			try {
				const client = await openClient(engine, server.port, cleanups, false);
				await settle(client.closed, "peer closed");
				await waitFor(
					() => failing.length,
					(n) => n > 0,
					WAIT_MS,
					5,
					"session accepted",
				);
				await withTimeout(
					failing[0]!.closed,
					WAIT_MS,
					"failing session closed",
				);
				expect(printed.filter((line) => line.includes(SECRET))).toEqual([
					`[webtransport] E_INTERNAL: onSession callback threw: ${SECRET}`,
				]);
			} finally {
				spy.mockRestore();
				for (const c of cleanups.reverse()) {
					try {
						await c();
					} catch {}
				}
				await withTimeout(server.close(), WAIT_MS, "server close");
			}
		});
	}
});

test("onSession logs a non-Error rejection with its exact peer", () => {
	expect(
		onSessionFailureEvent("rejected", 17, {
			sessionId: "s",
			peerIp: "::1",
			peerPort: 83,
		}),
	).toEqual({
		level: "error",
		msg: "E_INTERNAL: onSession callback rejected: 17",
		sessionId: "s",
		peerIp: "::1",
		peerPort: 83,
	});
});
