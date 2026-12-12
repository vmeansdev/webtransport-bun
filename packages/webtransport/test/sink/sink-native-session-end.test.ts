/**
 * A native read sink whose stream ends with the peer's session reports the
 * session ending (an `error` record with E_SESSION_CLOSED), not a stream reset
 * carrying the draft's WT_SESSION_GONE code, whichever engine the peer runs
 * and whichever side closes. A real application reset still arrives as a
 * `reset` record with its code.
 */
import { describe, expect, test } from "bun:test";
import {
	connect,
	createServer,
	openReadSink,
	type StreamSinkHandle,
	WT_RESET,
} from "../../src/index.js";
import type { SinkRecord } from "../../src/sink-reader.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { nextWithTimeout, withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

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

function drainInWorker(
	handle: StreamSinkHandle,
	deadlineMs: number,
): Promise<{ records: SinkRecord[]; endState: string }> {
	const worker = new Worker(
		new URL("../helpers/sink-worker.ts", import.meta.url).href,
	);
	return new Promise((resolve, reject) => {
		worker.onmessage = (event) => {
			worker.terminate();
			resolve(event.data as { records: SinkRecord[]; endState: string });
		};
		worker.onerror = (event) => {
			worker.terminate();
			reject(new Error(`sink worker failed: ${event.message}`));
		};
		worker.postMessage({
			sab: handle.buffer,
			descriptor: handle.descriptor,
			deadlineMs,
		});
	});
}

type Client = {
	stream: {
		write(bytes: Uint8Array): Promise<void>;
		abort(code: number): Promise<void>;
	};
	close(): void;
	dispose(): Promise<void>;
};

async function openClient(
	engine: "native" | "wasm",
	port: number,
): Promise<Client> {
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
		const stream = await session.createBidirectionalStream();
		stream.on("error", () => {});
		return {
			stream: {
				write: (bytes) =>
					new Promise((resolve, reject) =>
						stream.write(bytes, (err) => (err ? reject(err) : resolve())),
					),
				abort: async (code) =>
					(stream as unknown as Record<symbol, (code: number) => void>)[
						WT_RESET
					]?.(code),
			},
			close: () => session.close({ code: 7, reason: "bye" }),
			dispose: async () => session.close(),
		};
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
		}),
		WAIT_MS,
		"wasm connect",
	);
	const wt = new WasmWebTransport(session);
	await withTimeout(wt.ready, WAIT_MS, "wasm ready");
	const bidi = await wt.createBidirectionalStream();
	const writer = bidi.writable.getWriter();
	writer.closed.catch(() => {});
	return {
		stream: {
			write: (bytes) => writer.write(bytes),
			abort: (code) => writer.abort(code),
		},
		close: () => wt.close({ closeCode: 7, reason: "bye" }),
		dispose: async () => {
			manager.close();
			udp.close?.();
		},
	};
}

async function sinkTerminal(
	clientEngine: "native" | "wasm",
	end: (client: Client, session: { close(info?: unknown): void }) => unknown,
): Promise<SinkRecord | undefined> {
	if (!cert) throw new Error("wasm pkg unavailable");
	const sunk = Promise.withResolvers<{
		handle: StreamSinkHandle;
		session: { close(info?: unknown): void };
	}>();
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: async (session) => {
			const next = await nextWithTimeout(
				session.incomingBidirectionalStreams[Symbol.asyncIterator](),
				WAIT_MS,
				"sink accept",
			);
			if (next.done) throw new Error("no incoming stream");
			sunk.resolve({
				handle: openReadSink(next.value as never, { ringBytes: 65536 }),
				session,
			});
		},
	});
	const client = await openClient(clientEngine, server.address.port);
	try {
		await withTimeout(
			client.stream.write(Uint8Array.of(1, 2, 3)),
			WAIT_MS,
			"first write",
		);
		const { handle, session } = await withTimeout(
			sunk.promise,
			WAIT_MS,
			"sink opened",
		);
		const drained = drainInWorker(handle, WAIT_MS);
		await end(client, session);
		const { records } = await drained;
		return records.at(-1);
	} finally {
		await client.dispose();
		await withTimeout(server.close(), WAIT_MS, "server close");
	}
}

describe.skipIf(!wasmAvailable)(
	"a native read sink when its session ends",
	() => {
		for (const client of ["native", "wasm"] as const) {
			test(`the ${client} client closes the session: E_SESSION_CLOSED`, async () => {
				const terminal = await sinkTerminal(client, (c) => c.close());
				expect({ type: terminal?.type, code: terminal?.code }).toEqual({
					type: "error",
					code: "E_SESSION_CLOSED",
				});
			}, 20_000);

			test(`the server closes the session under a ${client} client: E_SESSION_CLOSED`, async () => {
				const terminal = await sinkTerminal(client, (_c, session) =>
					session.close({ code: 7, reason: "bye" }),
				);
				expect({ type: terminal?.type, code: terminal?.code }).toEqual({
					type: "error",
					code: "E_SESSION_CLOSED",
				});
			}, 20_000);

			test(`the ${client} client resets the stream with 42: a reset record with 42`, async () => {
				const terminal = await sinkTerminal(client, (c) => c.stream.abort(42));
				expect({ type: terminal?.type, code: terminal?.code }).toEqual({
					type: "reset",
					code: 42,
				});
			}, 20_000);
		}
	},
);
