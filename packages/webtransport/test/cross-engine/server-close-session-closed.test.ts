/**
 * What a server-side session's own `closed` reports when `server.close()` ends
 * it, on both engines, through the root servers and `/portable`, for all four
 * client × server pairs. Native reports the shutdown pair it puts on the wire
 * (3993 / E_SERVER_CLOSING); wasm reports its endpoint close (0 / "endpoint
 * closed"). A session the application closed just before, or one the peer
 * closed, keeps its own pair, and the client's view is the wire pair.
 */
import { describe, expect, test } from "bun:test";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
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
	await withTimeout(
		(async () => {
			while (sessions.length < n) await Bun.sleep(5);
		})(),
		WAIT_MS,
		`${n} server sessions`,
	);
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
							// On the wire the app's close and the shutdown race: a native
							// server's client can read either pair. Only the server side is
							// pinned to the app's pair.
							const appClient = await withTimeout(
								appClosed.closed,
								WAIT_MS,
								"app-closed client closed",
							);
							const eitherPair: CloseInfo[] = [
								{ code: 7, reason: "bye" },
								SHUTDOWN_PAIR[serverEngine],
							];
							expect(eitherPair).toContainEqual({
								code: appClient.closeCode,
								reason: appClient.reason,
							});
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
