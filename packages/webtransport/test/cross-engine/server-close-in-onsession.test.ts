/**
 * `server.close()` called synchronously inside `onSession` still tells the
 * client: its `closed` resolves with the server's shutdown pair, for all four
 * client × server pairs. A wasm server used to free its endpoint before the
 * CONNECTION_CLOSE left, so the client waited for its idle timeout.
 */
import { describe, expect, test } from "bun:test";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	createServer as createNativeRootServer,
	WebTransport,
} from "../../src/index.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";

const WAIT_MS = 5000;
const SHUTDOWN_PAIR: Record<Engine, { closeCode: number; reason: string }> = {
	native: { closeCode: 3993, reason: "E_SERVER_CLOSING" },
	wasm: { closeCode: 0, reason: "endpoint closed" },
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

/** A root server whose `onSession` closes the server before returning. */
async function selfClosingServer(
	engine: Engine,
): Promise<{ port: number; closed: Promise<void> }> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	let server: { close(): Promise<void> } | null = null;
	let markClosed!: (p: Promise<void>) => void;
	const closed = new Promise<Promise<void>>((r) => {
		markClosed = r;
	}).then((p) => p);
	const onSession = () => {
		if (server) markClosed(server.close());
	};
	if (engine === "native") {
		const s = createNativeRootServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			onSession,
		});
		server = s;
		return { port: s.address.port, closed };
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = udp.localPort as number;
	server = await createWasmRootServer({
		host: "127.0.0.1",
		port,
		tls,
		wasm,
		bind: async () => udp,
		onSession,
	});
	return { port, closed };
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
		wt.ready.catch(() => {});
		cleanups.push(() => wt.close());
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
	return new WasmWebTransport(session);
}

const ENGINES: Engine[] = ["native", "wasm"];

describe.skipIf(!wasmAvailable)("server.close() inside onSession", () => {
	for (const serverEngine of ENGINES) {
		for (const clientEngine of ENGINES) {
			test(`${clientEngine} client → ${serverEngine} server: the client learns of the close`, async () => {
				const server = await selfClosingServer(serverEngine);
				const cleanups: (() => unknown)[] = [];
				try {
					const client = await openClient(clientEngine, server.port, cleanups);
					const info = await withTimeout(
						client.closed,
						WAIT_MS,
						"client closed",
					);
					expect(info).toEqual(SHUTDOWN_PAIR[serverEngine]);
					await withTimeout(server.closed, WAIT_MS, "server close");
				} finally {
					for (const c of cleanups.reverse()) {
						try {
							await c();
						} catch {}
					}
				}
			}, 20000);
		}
	}
});
