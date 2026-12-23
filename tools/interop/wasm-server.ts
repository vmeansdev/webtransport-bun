#!/usr/bin/env bun
/**
 * WASM WebTransport server for Playwright interop against a real Chromium client.
 * Drives the Rust quinn-proto wasm endpoint over real localhost UDP via Bun.
 * Echoes datagrams and streams; exposes the dynamic cert hash over a health server.
 */

import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { serveOverUdp } from "../../packages/webtransport/src/wasm/api.ts";
import type { WasmModule } from "../../packages/webtransport/src/wasm/endpoint/endpoint.ts";
import { BunUdpTransport } from "../../packages/webtransport/src/wasm/transport/bun-udp.ts";

const QUIC_PORT = 4435;
const HEALTH_PORT = 4436;

// Command channel, mirroring addon-server.ts so both backends get the same
// Chromium close/reset coverage. Datagrams that are not commands are echoed.
// WT_INTEROP_TRACE=1 logs what the server sees, to tell a browser that never
// opened a stream from a server that never answered one.
const trace: (message: string) => void =
	process.env.WT_INTEROP_TRACE === "1"
		? (message) => console.error(`[wasm-server] ${message}`)
		: () => {};
const CLOSE_SIGNAL = "__WT_CLOSE_4001__";
/** A unidirectional stream that starts with this is consumed and not echoed. */
const NO_ECHO = "__WT_NOECHO__";
/** `__WT_RESET_<code>__` — open a uni stream to the client, write one byte, and arm a reset with `code`. */
const RESET_SIGNAL = /^__WT_RESET_(\d+)__$/;
// The reset waits for __WT_RESET_FIRE__, which the client sends once it holds
// the stream. Chromium drops a RESET_STREAM that reaches Blink before the
// stream's accept reply (WebTransport::OnReceivedResetStream returns early when
// the id is not in incoming_stream_map_, unlike OnIncomingStreamClosed, which
// buffers that race); the two arrive on different Mojo pipes, so resetting
// right after opening the stream intermittently loses the reset and the
// client's read hangs.
const RESET_FIRE_SIGNAL = "__WT_RESET_FIRE__";

const pkgPath = fileURLToPath(
	new URL("../../crates/wasm/pkg/webtransport_wasm.js", import.meta.url),
);
if (!existsSync(pkgPath)) {
	console.error(
		`wasm-server: wasm pkg missing at ${pkgPath}; run 'bun run build:wasm' from repo root`,
	);
	process.exit(1);
}
const wasm = (await import(pkgPath)) as unknown as WasmModule;

const { manager, certHashBase64 } = await serveOverUdp(
	wasm,
	BunUdpTransport.bind,
	{
		localAddress: "127.0.0.1",
		localPort: QUIC_PORT,
		commonName: "localhost",
		validityDays: 14,
		// The past-the-window checks open hundreds of streams in well under a
		// second. The default stream-open rate limit (200/s, burst 400) would
		// reject the excess with STOP_SENDING, which is the limiter doing its
		// job and not what these checks are about. Rejected streams also make
		// Firefox wait for stream credit, which is where it loses a pending
		// open (see the past-the-window check).
		rateLimits: { streamOpensPerSec: 20_000, streamOpensBurst: 40_000 },
		// With tracing on, print the engine's own log events (closes, rejects).
		...(process.env.WT_INTEROP_TRACE === "1"
			? {
					log: (event: { type: string }) =>
						trace(`log ${JSON.stringify(event)}`),
				}
			: {}),
		// WT_INTEROP_WT_MAX_SESSIONS overrides the sessions-per-connection
		// setting the server advertises (default: the engine's own).
		...(process.env.WT_INTEROP_WT_MAX_SESSIONS
			? { wtMaxSessions: Number(process.env.WT_INTEROP_WT_MAX_SESSIONS) }
			: {}),
		onSession: (session) => {
			const decoder = new TextDecoder();
			trace("session opened");
			let armedReset: Promise<() => void> | undefined;
			const handleReset = (text: string): boolean => {
				const reset = RESET_SIGNAL.exec(text);
				if (reset) {
					const out = session.createUnidirectionalStream();
					const code = Number(reset[1]);
					armedReset = out
						.writeAll(new Uint8Array([0x01]))
						.then(() => () => out.reset(code));
					armedReset.catch(() => {});
					return true;
				}
				if (text === RESET_FIRE_SIGNAL) {
					armedReset?.then((fire) => fire()).catch(() => {});
					armedReset = undefined;
					return true;
				}
				return false;
			};
			// Datagram echo, minus the command channel.
			session.onDatagram((d) => {
				const text = decoder.decode(d);
				trace(`datagram ${d.length}B`);
				if (text === CLOSE_SIGNAL) {
					session.close({ code: 4001, reason: "interop-close" });
					return;
				}
				if (handleReset(text)) return;
				// Server-side helpers for checks that send more than Safari's
				// announced 100 streams and 8 MiB: a uni-stream burst and a bulk
				// push. Neither is an echo, so the client only counts what arrives.
				const burst = /^__WT_UNI_BURST_(\d+)__$/.exec(text);
				if (burst) {
					void (async () => {
						let opened = 0;
						try {
							const deadline = Date.now() + 20_000;
							for (let i = 0; i < Number(burst[1]); i += 1) {
								// QUIC's own stream credit comes back as the browser
								// reads; wait for it rather than fail the probe.
								let out: ReturnType<typeof session.createUnidirectionalStream>;
								for (;;) {
									try {
										out = session.createUnidirectionalStream();
										break;
									} catch (e) {
										if (Date.now() > deadline) throw e;
										await Bun.sleep(10);
									}
								}
								await out.writeAll(new Uint8Array([i & 0xff]));
								out.finish();
								opened += 1;
							}
							trace(`uni burst: opened ${opened}`);
						} catch (e) {
							trace(`uni burst: stopped at ${opened}: ${String(e)}`);
						}
					})();
					return;
				}
				const push = /^__WT_PUSH_(\d+)__$/.exec(text);
				if (push) {
					void (async () => {
						const total = Number(push[1]);
						const chunk = new Uint8Array(64 * 1024);
						let sent = 0;
						try {
							const out = session.createUnidirectionalStream();
							while (sent < total) {
								const n = Math.min(chunk.length, total - sent);
								await out.writeAll(chunk.subarray(0, n));
								sent += n;
							}
							out.finish();
							trace(`push: sent ${sent}`);
						} catch (e) {
							trace(`push: stopped at ${sent}: ${String(e)}`);
						}
					})();
					return;
				}
				session.sendDatagram(d);
			});
			// Stream echo
			session.onIncomingStream((stream) => {
				trace(`incoming ${stream.bidi ? "bidi" : "uni"} stream`);
				if (stream.bidi) {
					// Echo received data back on the same bidi stream. writeAll
					// waits out closed flow-control windows (bare write() may
					// accept only part of a chunk); serialize so chunks don't
					// interleave. FIN the echo when the peer FINs, or a client
					// reading to completion hangs forever.
					let queue = Promise.resolve();
					stream.onData((data, fin) => {
						trace(`bidi data ${data.length}B fin=${fin}`);
						queue = queue
							.then(async () => {
								if (data.length > 0) await stream.writeAll(data);
								if (fin) stream.finish();
							})
							.catch(() => {});
					});
				} else {
					// Uni: collect inbound, then echo back on a NEW uni stream.
					const chunks: Uint8Array[] = [];
					stream.onData((data, fin) => {
						trace(`uni data ${data.length}B fin=${fin}`);
						if (data.length > 0) chunks.push(data.slice());
						if (fin) {
							const total = chunks.reduce((n, c) => n + c.length, 0);
							const buf = new Uint8Array(total);
							let off = 0;
							for (const c of chunks) {
								buf.set(c, off);
								off += c.length;
							}
							// Installed browsers send reset controls on reliable uni
							// streams. Interpret only complete, marked commands at FIN.
							const prefix = "__WT_CONTROL__";
							if (
								decoder.decode(buf.subarray(0, prefix.length)) === prefix &&
								handleReset(decoder.decode(buf.subarray(prefix.length)))
							)
								return;
							// A stream that starts with the marker is only counted:
							// the past-the-window checks open hundreds of them and
							// must not need the client to read as many back.
							if (decoder.decode(buf.subarray(0, NO_ECHO.length)) === NO_ECHO) {
								return;
							}
							const out = session.createUnidirectionalStream();
							(buf.length > 0 ? out.writeAll(buf) : Promise.resolve())
								.then(() => out.finish())
								.catch(() => {});
						}
					});
				}
			});
		},
	},
);

const healthServer = Bun.serve({
	hostname: "127.0.0.1",
	port: HEALTH_PORT,
	fetch(req) {
		const url = new URL(req.url);
		if (url.pathname === "/execution-identity") {
			return Response.json(
				{ executionIdentity: "wasm-under-bun" },
				{ headers: { "Cache-Control": "no-store" } },
			);
		}
		if (url.pathname === "/cert-hash") {
			return new Response(
				JSON.stringify({
					hashBase64: certHashBase64,
					instance: process.env.WT_INSTALLED_BROWSER_INSTANCE,
					executionIdentity: "wasm-under-bun",
				}),
				{
					headers: {
						"Content-Type": "application/json; charset=utf-8",
						"Cache-Control": "no-store",
					},
				},
			);
		}
		return new Response(null, { status: 200 });
	},
});
console.log(`wasm-server: Health on http://127.0.0.1:${HEALTH_PORT}`);

console.log(`wasm-server: WebTransport on https://127.0.0.1:${QUIC_PORT}`);
console.log(`wasm-server: certHashBase64=${certHashBase64}`);

function stopServer() {
	healthServer.stop();
	manager.close();
	process.exit(0);
}
process.on("SIGINT", stopServer);
if (process.env.WT_INSTALLED_BROWSER_INSTANCE) {
	process.on("message", (message) => {
		if (message === "stop-installed-wasm") stopServer();
	});
	process.once("disconnect", stopServer);
}
