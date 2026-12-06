#!/usr/bin/env bun
/**
 * WASM WebTransport server for Playwright interop against a real Chromium client.
 * Drives the Rust quinn-proto wasm endpoint over real localhost UDP via Bun.
 * Echoes datagrams and streams; exposes the dynamic cert hash over a health server.
 */

import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { serveOverUdp } from "../../packages/webtransport/src/backend.ts";
import type { WasmModule } from "../../packages/webtransport/src/backend-wasm.ts";
import { BunUdpTransport } from "../../packages/webtransport/src/bun-udp.ts";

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
			trace(
				`peer settings ${JSON.stringify(manager.endpoint.peerSettings(session.conn))}`,
			);
			// WT_INTEROP_GRANT_CAPSULES=1 grants stream and data credit with
			// flow-control capsules as soon as the session opens, without
			// advertising any flow-control setting (phase-0 instrumentation).
			if (process.env.WT_INTEROP_GRANT_CAPSULES === "1") {
				const grants: [string, bigint, bigint][] = [
					["WT_MAX_STREAMS bidi", 0x190b4d3fn, 1n << 30n],
					["WT_MAX_STREAMS uni", 0x190b4d40n, 1n << 30n],
					["WT_MAX_DATA", 0x190b4d3dn, (1n << 62n) - 1n],
				];
				for (const [name, kind, value] of grants) {
					const sent = manager.endpoint.debugSendSessionCapsule(
						session.conn,
						session.sessionId,
						kind,
						value,
					);
					trace(`granted ${name}: ${sent}`);
				}
			}
			// With tracing on, report the capsules the peer sends that the
			// engine does not understand (flow-control credit, for one).
			if (process.env.WT_INTEROP_TRACE === "1") {
				const poll = setInterval(() => {
					for (const c of manager.endpoint.debugTakeSkippedCapsules(
						session.conn,
					)) {
						trace(`peer capsule session=${c[0]} type=${c[1]} value=${c[2]}`);
					}
				}, 100);
				void session.closed.finally(() => clearInterval(poll)).catch(() => {});
			}
			let armedReset: Promise<() => void> | undefined;
			// Datagram echo, minus the command channel.
			session.onDatagram((d) => {
				const text = decoder.decode(d);
				trace(`datagram ${d.length}B`);
				if (text === CLOSE_SIGNAL) {
					session.close({ code: 4001, reason: "interop-close" });
					return;
				}
				const reset = RESET_SIGNAL.exec(text);
				if (reset) {
					const out = session.createUnidirectionalStream();
					const code = Number(reset[1]);
					armedReset = out
						.writeAll(new Uint8Array([0x01]))
						.then(() => () => out.reset(code));
					armedReset.catch(() => {});
					return;
				}
				// Phase-0 probes: how the browser treats a server that goes past
				// the limits the browser announced.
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
				if (text === RESET_FIRE_SIGNAL) {
					armedReset?.then((fire) => fire()).catch(() => {});
					armedReset = undefined;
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

// WT_INTEROP_EXTRA_SETTINGS="0x2b64=100,0x2b65=100" appends those pairs to the
// SETTINGS the server sends (phase-0 instrumentation).
if (process.env.WT_INTEROP_EXTRA_SETTINGS) {
	manager.endpoint.debugSetExtraSettings(
		process.env.WT_INTEROP_EXTRA_SETTINGS.split(",").map((pair) => {
			const [id, value] = pair.split("=");
			return [BigInt(id ?? ""), BigInt(value ?? "")] as [bigint, bigint];
		}),
	);
}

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

process.on("SIGINT", () => {
	healthServer.stop();
	manager.close();
	process.exit(0);
});
