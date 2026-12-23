/**
 * A server that closes a session inside `onSession`, before the client has
 * done anything with it, gives every client × server pair the same answer: the
 * connect resolves and `closed` carries the server's code and reason, through
 * the root connect and through the W3C facade.
 *
 * A wasm server sends the CONNECT response and the close in one flight, so the
 * native client sees the session end before JavaScript takes its handle; until
 * 1.0.0 that connect rejected with a bare E_SESSION_CLOSED and lost the pair.
 */
import { describe, expect, test } from "bun:test";
import {
	connect as connectNative,
	createServer as createNativeServer,
	WebTransport,
} from "../../src/index.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type ServerSession = { close(info?: { code?: number; reason?: string }): void };
type Cleanups = (() => unknown)[];

const WAIT_MS = 5000;
const CLOSE = { code: 401, reason: "nope" };
const ENGINES: Engine[] = ["native", "wasm"];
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
): Promise<{ port: number; close(): Promise<void> }> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	const onSession = (s: ServerSession) => s.close({ ...CLOSE });
	if (engine === "native") {
		const server = createNativeServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			onSession,
		});
		return { port: server.address.port, close: () => server.close() };
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = udp.localPort as number;
	const server = await createWasmServer({
		host: "127.0.0.1",
		port,
		tls,
		wasm,
		bind: async () => udp,
		onSession,
	});
	return { port, close: () => server.close() };
}

const nativeHashes = () => [
	{
		algorithm: "sha-256" as const,
		value: Buffer.from(cert!.hashBase64, "base64"),
	},
];

async function wasmConnect(port: number, cleanups: Cleanups) {
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await connectWasm(
		wasm!,
		udp,
		"localhost",
		"127.0.0.1:0",
		`127.0.0.1:${port}`,
		{ certHashBase64: cert!.hashBase64 },
	);
	cleanups.push(() => manager.close());
	return session;
}

async function rootConnect(engine: Engine, port: number, cleanups: Cleanups) {
	if (engine === "wasm") return wasmConnect(port, cleanups);
	const session = await connectNative(`https://127.0.0.1:${port}`, {
		serverCertificateHashes: nativeHashes(),
	});
	cleanups.push(() => session.close());
	return session;
}

async function facade(engine: Engine, port: number, cleanups: Cleanups) {
	if (engine === "native") {
		const wt = new WebTransport(`https://127.0.0.1:${port}`, {
			serverCertificateHashes: nativeHashes(),
		});
		cleanups.push(() => wt.close());
		return wt;
	}
	return new WasmWebTransport(await wasmConnect(port, cleanups));
}

function settle<T>(promise: Promise<T>, label: string) {
	return withTimeout(
		promise.then(
			(value) => ({ ok: true as const, value }),
			(err: { code?: string; message?: string }) => ({
				ok: false as const,
				code: err?.code,
				message: String(err?.message ?? err),
			}),
		),
		WAIT_MS,
		label,
	);
}

async function withServer(
	serverEngine: Engine,
	run: (port: number, cleanups: Cleanups) => Promise<void>,
) {
	const server = await startServer(serverEngine);
	const cleanups: Cleanups = [];
	try {
		await run(server.port, cleanups);
	} finally {
		for (const c of cleanups.reverse()) {
			try {
				await c();
			} catch {}
		}
		await withTimeout(server.close(), WAIT_MS, "server close");
	}
}

describe.skipIf(!wasmAvailable)(
	"server closes the session in onSession",
	() => {
		for (const serverEngine of ENGINES) {
			for (const clientEngine of ENGINES) {
				const pair = `${clientEngine} client → ${serverEngine} server`;

				test(`${pair}: connect() resolves and closed carries the server's pair`, async () => {
					await withServer(serverEngine, async (port, cleanups) => {
						const session = await settle(
							rootConnect(clientEngine, port, cleanups),
							"connect",
						);
						expect(session.ok).toBe(true);
						if (!session.ok) return;
						const closed = await settle(session.value.closed, "closed");
						expect(closed).toEqual({ ok: true, value: CLOSE });
					});
				}, 20000);

				test(`${pair}: W3C facade ready resolves and closed carries the server's pair`, async () => {
					await withServer(serverEngine, async (port, cleanups) => {
						const wt = await facade(clientEngine, port, cleanups);
						const ready = await settle(wt.ready, "ready");
						const closed = await settle(wt.closed, "closed");
						expect({ ready, closed }).toEqual({
							ready: { ok: true, value: undefined },
							closed: {
								ok: true,
								value: { closeCode: CLOSE.code, reason: CLOSE.reason },
							},
						});
					});
				}, 20000);
			}
		}
	},
);
