/**
 * A native client reading a bidi stream while a write on the same stream is
 * blocked (the server never reads it) as the server finishes its reply and
 * closes the session: the write fails with E_SESSION_CLOSED, and the read is
 * still read through. The W3C facade's reader gets the whole reply and a clean
 * end; a root Node `Duplex` gets every byte, then E_SESSION_CLOSED when the
 * write's failure errors the stream (one error state for both halves). Never
 * E_STREAM_RESET: the peer reset nothing (docs/SPEC.md, "Streams at session
 * end"). Until 1.0.0 the read was cut short, and the facade's failed with
 * E_STREAM_RESET and a null code.
 */
import { afterAll, describe, expect, it } from "bun:test";
import type { Duplex } from "node:stream";
import { connect, WebTransport } from "../../../src/index.js";
import {
	createServer,
	type PortableServerSession,
} from "../../../src/portable.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { generateLocalhostCert } from "../../helpers/certs.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const REPLY = 100_000;
const BLOCKED_WRITE = 8 << 20;
const ROUNDS = 6;
const WAIT_MS = 6000;

const generated = generateLocalhostCert();
if (!generated) throw new Error("failed to generate the test certificate");
const cert = generated;
afterAll(() => cert.cleanup());

async function replyThenClose(session: PortableServerSession): Promise<void> {
	const accepted = await readWithTimeout(
		session.incomingBidirectionalStreams.getReader(),
		WAIT_MS,
		"accept",
	);
	if (accepted.done) return;
	await readWithTimeout(accepted.value.readable.getReader(), WAIT_MS, "go");
	const writer = accepted.value.writable.getWriter();
	await writer.write(new Uint8Array(REPLY).fill(5));
	await writer.close();
	session.close({ code: 4000, reason: "done" });
}

async function startServer(backend: "native" | "wasm") {
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	if (backend === "native") {
		return createServer({ backend, port: 0, tls, onSession: replyThenClose });
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	return createServer({
		backend,
		port: udp.localPort as number,
		tls,
		wasmModule: await loadWasmModule(),
		wasmBind: async () => udp,
		onSession: replyThenClose,
	});
}

type Outcome = { bytes: number; end: string; write: string };

async function facadeRound(url: string): Promise<Outcome> {
	const wt = new WebTransport(url, { tls: { insecureSkipVerify: true } });
	wt.closed.catch(() => {});
	try {
		await withTimeout(wt.ready, WAIT_MS, "ready");
		const stream = await wt.createBidirectionalStream();
		const writer = stream.writable.getWriter();
		const write = writer.write(new Uint8Array(BLOCKED_WRITE)).then(
			() => "resolved",
			(e: { code?: string }) => e.code ?? "error",
		);
		const reader = stream.readable.getReader();
		let bytes = 0;
		let end = "clean";
		try {
			for (;;) {
				const next = await readWithTimeout(reader, WAIT_MS, "reply");
				if (next.done) break;
				bytes += next.value.byteLength;
			}
		} catch (e) {
			end = (e as { code?: string }).code ?? "error";
		}
		return { bytes, end, write: await withTimeout(write, WAIT_MS, "write") };
	} finally {
		wt.close();
	}
}

async function nodeRound(url: string): Promise<Outcome> {
	const session = await withTimeout(
		connect(url, { tls: { insecureSkipVerify: true } }),
		WAIT_MS,
		"connect",
	);
	try {
		const stream = (await session.createBidirectionalStream()) as Duplex;
		stream.on("error", () => {});
		const write = new Promise<string>((resolve) =>
			stream.write(new Uint8Array(BLOCKED_WRITE), (e) =>
				resolve((e as { code?: string } | null)?.code ?? "resolved"),
			),
		);
		const done = new Promise<string>((resolve) => {
			// The readable may emit FIN before the pending write errors the shared Duplex.
			stream.once("close", () => resolve("closed without error"));
			stream.once("error", (e) =>
				resolve((e as { code?: string }).code ?? "error"),
			);
		});
		let bytes = 0;
		stream.on("data", (chunk: Uint8Array) => {
			bytes += chunk.byteLength;
		});
		const end = await withTimeout(done, WAIT_MS, "reply");
		return { bytes, end, write: await withTimeout(write, WAIT_MS, "write") };
	} finally {
		session.close();
	}
}

for (const backend of ["native", "wasm"] as const) {
	describe.skipIf(backend === "wasm" && !wasmAvailable)(
		`a native client read beside a blocked write, ${backend} server`,
		() => {
			it("reads the reply through on the W3C facade and a Node Duplex", async () => {
				const server = await startServer(backend);
				const url = `https://127.0.0.1:${server.address.port}`;
				try {
					for (let i = 0; i < ROUNDS; i++) {
						expect(await facadeRound(url)).toEqual({
							bytes: REPLY,
							end: "clean",
							write: "E_SESSION_CLOSED",
						});
						const node = await nodeRound(url);
						expect(node.bytes).toBe(REPLY);
						expect(node.end).toBe("E_SESSION_CLOSED");
						expect(node.write).toBe("E_SESSION_CLOSED");
					}
				} finally {
					await withTimeout(server.close(), WAIT_MS, "server close");
				}
			}, 120_000);
		},
	);
}
