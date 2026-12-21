/**
 * What a server-side session's own `closed` reports when `server.close()` ends
 * it, on both engines, through the root servers and `/portable`, for all four
 * client × server pairs. Native reports the shutdown pair it puts on the wire
 * (3993 / E_SERVER_CLOSING); wasm reports its endpoint close (0 / "endpoint
 * closed"). A session the application closed just before, or one the peer
 * closed, keeps its own pair on both sides: shutdown waits for the
 * application's close to go out rather than overwrite it.
 */
import { describe, expect, spyOn, test } from "bun:test";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { createServerCloseContract } from "../../src/native/server/server-close.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Surface = "root" | "portable";
type CloseInfo = { code?: number; reason?: string };
type ServerSession = {
	closed: Promise<CloseInfo>;
	close(info?: CloseInfo): void;
};

const WAIT_MS = 5000;
const SHUTDOWN_PAIR: Record<Engine, { code: number; reason: string }> = {
	native: { code: 3993, reason: "E_SERVER_CLOSING" },
	wasm: { code: 0, reason: "endpoint closed" },
};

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
	onSession: (s: ServerSession) => void,
): Promise<{ port: number; close(): Promise<void> }> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	if (engine === "native") {
		const opts = { host: "127.0.0.1", port: 0, tls, onSession };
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
				})
			: await createPortableServer({
					host: "127.0.0.1",
					port,
					backend: "wasm",
					tls,
					wasmModule: wasm,
					wasmBind: async () => udp,
					onSession,
				});
	return { port, close: () => server.close() };
}

async function openClient(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
): Promise<WebTransport | WasmWebTransport> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	if (engine === "native") {
		const wt = new WebTransport(`https://127.0.0.1:${port}`, {
			serverCertificateHashes: [
				{ algorithm: "sha-256", value: Buffer.from(cert.hashBase64, "base64") },
			],
		});
		cleanups.push(() => wt.close());
		await withTimeout(wt.ready, WAIT_MS, "native client ready");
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
	await withTimeout(wt.ready, WAIT_MS, "wasm client ready");
	return wt;
}

const pair = (info: CloseInfo) => ({ code: info.code, reason: info.reason });

async function waitForSessions(sessions: ServerSession[], n: number) {
	const deadline = performance.now() + WAIT_MS;
	while (sessions.length < n) {
		if (performance.now() >= deadline)
			throw new Error(`timeout waiting for ${n} server sessions`);
		await Bun.sleep(5);
	}
}

const ENGINES: Engine[] = ["native", "wasm"];
const SURFACES: Surface[] = ["root", "portable"];

describe.skipIf(!wasmAvailable)(
	"server.close() and a server session's own closed",
	() => {
		for (const surface of SURFACES) {
			for (const serverEngine of ENGINES) {
				for (const clientEngine of ENGINES) {
					test(`${surface}: ${clientEngine} client → ${serverEngine} server`, async () => {
						const sessions: ServerSession[] = [];
						const server = await startServer(serverEngine, surface, (s) => {
							sessions.push(s);
						});
						const cleanups: (() => unknown)[] = [];
						let serverClosed = false;
						try {
							const live = await openClient(
								clientEngine,
								server.port,
								cleanups,
							);
							await waitForSessions(sessions, 1);
							const appClosed = await openClient(
								clientEngine,
								server.port,
								cleanups,
							);
							await waitForSessions(sessions, 2);
							const peerClosed = await openClient(
								clientEngine,
								server.port,
								cleanups,
							);
							await waitForSessions(sessions, 3);
							const [liveSession, appSession, peerSession] = sessions as [
								ServerSession,
								ServerSession,
								ServerSession,
							];

							peerClosed.close({ closeCode: 9, reason: "peer gone" });
							const peerOwn = await withTimeout(
								peerSession.closed,
								WAIT_MS,
								"peer-closed session closed",
							);
							expect(pair(peerOwn)).toEqual({ code: 9, reason: "peer gone" });

							appSession.close({ code: 7, reason: "bye" });
							await withTimeout(server.close(), WAIT_MS, "server close");
							serverClosed = true;

							const [liveOwn, appOwn] = await withTimeout(
								Promise.all([liveSession.closed, appSession.closed]),
								WAIT_MS,
								"server sessions closed",
							);
							expect(pair(liveOwn)).toEqual(SHUTDOWN_PAIR[serverEngine]);
							expect(pair(appOwn)).toEqual({ code: 7, reason: "bye" });

							const liveClient = await withTimeout(
								live.closed,
								WAIT_MS,
								"live client closed",
							);
							expect(liveClient).toEqual({
								closeCode: SHUTDOWN_PAIR[serverEngine].code,
								reason: SHUTDOWN_PAIR[serverEngine].reason,
							});
							// Shutdown does not re-close a session the application already
							// closed: its client reads the application's pair too.
							const appClient = await withTimeout(
								appClosed.closed,
								WAIT_MS,
								"app-closed client closed",
							);
							expect(appClient).toEqual({ closeCode: 7, reason: "bye" });
						} finally {
							for (const c of cleanups.reverse()) {
								try {
									await c();
								} catch {}
							}
							if (!serverClosed)
								await withTimeout(server.close(), WAIT_MS, "server close");
						}
					}, 20000);
				}
			}
		}
	},
);

// Waiting for an application's close to get out must not wait for the peer
// to close its connection: a wasm client keeps it open, and a gone peer never
// answers. Before the wait was bounded by the capsule's acknowledgement
// rather than by the session's end, these took about 1 s and 3 s.
const SHUTDOWN_BOUND_MS = 500;

describe.skipIf(!wasmAvailable)(
	"native server.close() after the application closed a session",
	() => {
		for (const peer of ["live", "gone", "no ACK"] as const) {
			test(`stays prompt with a ${peer} wasm client`, async () => {
				if (!wasm || !cert) throw new Error("wasm pkg unavailable");
				const sessions: ServerSession[] = [];
				const server = await startServer("native", "root", (s) => {
					sessions.push(s);
				});
				const udp = await BunUdpTransport.bind("127.0.0.1", 0);
				let manager: { close(): unknown } | undefined;
				let serverClosed = false;
				try {
					const connected = await withTimeout(
						connectWasm(
							wasm,
							udp,
							"localhost",
							"127.0.0.1:0",
							`127.0.0.1:${server.port}`,
							{ certHashBase64: cert.hashBase64 },
						),
						WAIT_MS,
						"wasm client connect",
					);
					manager = connected.manager;
					const client = new WasmWebTransport(connected.session);
					await withTimeout(client.ready, WAIT_MS, "wasm client ready");
					await waitForSessions(sessions, 1);
					if (peer === "gone") udp.close?.();
					// Keep the receive side open but cut the return path before
					// requesting close. Even a generated ACK cannot reach native.
					let suppressed = 0;
					if (peer === "no ACK") {
						udp.send = () => {
							suppressed++;
						};
					}
					sessions[0]!.close({ code: 7, reason: "bye" });
					const started = performance.now();
					await withTimeout(server.close(), WAIT_MS, "server close");
					serverClosed = true;
					expect(performance.now() - started).toBeLessThan(SHUTDOWN_BOUND_MS);
					if (peer !== "gone") {
						const info = await withTimeout(
							client.closed,
							WAIT_MS,
							"client closed",
						);
						expect(info).toEqual({ closeCode: 7, reason: "bye" });
						if (peer === "no ACK") expect(suppressed).toBeGreaterThan(0);
					}
				} finally {
					try {
						await manager?.close();
					} catch {}
					try {
						udp.close?.();
					} catch {}
					if (!serverClosed)
						await withTimeout(server.close(), WAIT_MS, "server close");
				}
			}, 20000);
		}
	},
);

test("native shutdown schedules only a necessary callback deadline", async () => {
	const schedule = spyOn(globalThis, "setTimeout");
	const cancel = spyOn(globalThis, "clearTimeout");
	const budget = 1234;
	try {
		for (const phase of ["idle", "during registration", "pending"]) {
			let pending = phase === "idle" ? 0 : 1;
			const close = createServerCloseContract({
				closeNative: async () => {},
				resolveOwnedSessions: () => {},
				pendingOnSessionCallbacks: () => pending,
				awaitOnSessionDrain() {
					if (phase === "during registration") pending = 0;
					return Promise.resolve().then(() => {
						pending = 0;
					});
				},
				drainTimeoutMs: budget,
			});
			// Register the harness watchdog before starting close, so every timer
			// installed during drain counts, including one with the wrong delay.
			const done = Promise.withResolvers<void>();
			const guarded = withTimeout(done.promise, WAIT_MS, "callback drain");
			const start = schedule.mock.calls.length;
			close().then(done.resolve, done.reject);
			await guarded;
			const timers = schedule.mock.calls.slice(start).map((args) => args[1]);
			expect(timers, `drain timers during ${phase}`).toEqual(
				phase === "pending" ? [budget] : [],
			);
			if (phase === "pending")
				expect(cancel).toHaveBeenCalledWith(
					schedule.mock.results[start]?.value,
				);
		}
	} finally {
		cancel.mockRestore();
		schedule.mockRestore();
	}
});
