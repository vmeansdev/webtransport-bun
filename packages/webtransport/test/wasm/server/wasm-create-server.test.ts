import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../../src/shared/errors.js";
import { connectWasm, serveOverUdp } from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { DirectSocketsUdpTransport } from "../../../src/wasm/transport/direct-sockets.js";
import {
	createIwaServer,
	createServer,
	loadWasmWebModule,
	memoizeSuccessfulLoad,
	resetWasmWebModuleLoaderForTests,
} from "../../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const pems = (c: { certPem: string; keyPem: string }) => ({
	certPem: c.certPem,
	keyPem: c.keyPem,
});

describe("wasm createServer plug-and-play", () => {
	test("rejects without UDPSocket when bind is not injected", async () => {
		await expect(
			createServer({
				port: 4433,
				tls: { allowSelfSigned: true },
				wasm: wasmAvailable ? wasm : ({} as never),
				onSession: () => {},
			}),
		).rejects.toThrow(/UDPSocket unavailable|E_UNSUPPORTED_ARGUMENT/);
	});

	test("rejects out-of-range ports", async () => {
		const relay = new InMemoryRelay();
		for (const port of [-1, 65536, 1.5]) {
			await expect(
				createServer({
					port,
					tls: { allowSelfSigned: true },
					wasm: wasmAvailable ? wasm : ({} as never),
					bind: async () => relay.a,
					onSession: () => {},
				}),
			).rejects.toThrow(/port must be an integer|E_INVALID_ARGUMENT/);
		}
	});

	test("port 0 without a transport-reported localPort is refused with E_INVALID_ARGUMENT", async () => {
		const message =
			"E_INVALID_ARGUMENT: bind() requested ephemeral port 0 but the transport did not report a bound localPort";
		const refusal = async (call: () => Promise<unknown>) => {
			try {
				await call();
				return "accepted";
			} catch (error) {
				if (!(error instanceof WebTransportError)) return String(error);
				return { code: error.code, message: error.message };
			}
		};
		const relay = new InMemoryRelay();
		let closes = 0;
		// InMemoryRelay endpoints do not report a bound port.
		const bind = async () => {
			const udp = relay.endpoint({ address: "127.0.0.1", port: 9 });
			const close = udp.close?.bind(udp);
			udp.close = () => {
				closes++;
				close?.();
			};
			return udp;
		};
		expect(
			await refusal(() =>
				createServer({
					port: 0,
					tls: { allowSelfSigned: true },
					wasm: wasmAvailable ? wasm : ({} as never),
					bind,
					onSession: () => {},
				}),
			),
		).toEqual({ code: "E_INVALID_ARGUMENT", message });
		expect(
			await refusal(() =>
				serveOverUdp(wasmAvailable ? wasm : ({} as never), bind, {
					localPort: 0,
					onSession: () => {},
				}),
			),
		).toEqual({ code: "E_INVALID_ARGUMENT", message });
		// The transport bind() handed over is released either way.
		expect(closes).toBe(2);
	});

	test("rejects empty PEM without allowSelfSigned", async () => {
		const relay = new InMemoryRelay();
		await expect(
			createServer({
				port: 4433,
				tls: {},
				wasm: wasmAvailable ? wasm : ({} as never),
				bind: async () => relay.a,
				onSession: () => {},
			}),
		).rejects.toThrow(/certPem\/keyPem required|E_TLS/);
	});

	test("refuses a generated-certificate validityDays or commonName it would clamp or misread", async () => {
		const relay = new InMemoryRelay();
		const cases: [Record<string, unknown>, string][] = [
			[
				{ validityDays: 365 },
				"tls.validityDays must be an integer in 1..14, got 365",
			],
			[
				{ validityDays: 0 },
				"tls.validityDays must be an integer in 1..14, got 0",
			],
			[
				{ validityDays: -5 },
				"tls.validityDays must be an integer in 1..14, got -5",
			],
			[
				{ validityDays: 1.5 },
				"tls.validityDays must be an integer in 1..14, got 1.5",
			],
			[
				{ validityDays: "x" },
				'tls.validityDays must be an integer in 1..14, got "x"',
			],
			[{ commonName: 5 }, "tls.commonName must be a non-empty string"],
			[{ commonName: "" }, "tls.commonName must be a non-empty string"],
		];
		for (const [tls, message] of cases) {
			const error = await createServer({
				port: 4433,
				tls: { allowSelfSigned: true, ...tls } as never,
				wasm: wasmAvailable ? wasm : ({} as never),
				bind: async () => relay.a,
				onSession: () => {},
			}).then(
				(server) => {
					void server.close();
					return null;
				},
				(e: { code?: string; message?: string }) => e,
			);
			expect(error).toMatchObject({
				code: "E_INVALID_ARGUMENT",
				message: `E_INVALID_ARGUMENT: ${message}`,
			});
		}
	});

	test("createIwaServer is an alias of createServer", () => {
		expect(createIwaServer).toBe(createServer);
	});

	test.skipIf(!wasmAvailable)(
		"port 0 over Bun UDP: address.port is the real bound port and serves traffic",
		async () => {
			const server = await createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { allowSelfSigned: true, commonName: "localhost" },
				wasm,
				bind: (host, port) => BunUdpTransport.bind(host, port),
				onSession: (session) => {
					session.onDatagram((d) => {
						void session.sendDatagram(d);
					});
				},
			});

			expect(server.address.port).toBeGreaterThan(0);
			expect(server.address.port).toBeLessThanOrEqual(65535);

			const clientUdp = await BunUdpTransport.connect(
				"127.0.0.1",
				server.address.port,
			);
			const { session: client, manager: clientMgr } = await connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${server.address.port}`,
				{ certHashBase64: server.certHashBase64 },
			);

			let dgram: Uint8Array | null = null;
			client.onDatagram((d) => {
				dgram = d.slice();
			});
			await client.sendDatagram(new TextEncoder().encode("ephemeral"));

			await withTimeout(
				(async () => {
					while (dgram === null) await Bun.sleep(5);
				})(),
				5000,
				"ephemeral-port datagram echo",
			);
			expect(new TextDecoder().decode(dgram as unknown as Uint8Array)).toBe(
				"ephemeral",
			);

			clientMgr.close();
			clientUdp.close();
			await server.close();
		},
	);

	test.skipIf(!wasmAvailable)(
		"every server close caller waits for the owned port to be released before rebinding",
		async () => {
			let bound = false;
			let releases = 0;
			let release!: () => void;
			const start = () =>
				createServer({
					wasm,
					port: 4433,
					tls: { allowSelfSigned: true },
					onSession() {},
					bind: async () => {
						if (bound) throw new Error("port still bound");
						bound = true;
						return {
							send() {},
							onPacket() {},
							close: () =>
								new Promise<void>((resolve) => {
									releases++;
									release = () => {
										bound = false;
										resolve();
									};
								}),
						};
					},
				});
			const server = await start();
			let reentered: Promise<void> | undefined;
			server.unwrap().onClosed(() => {
				reentered = server.close();
			});
			const closing = server.close();
			expect(server.close()).toBe(closing);
			expect(reentered).toBe(closing);
			expect(releases).toBe(1);
			await expect(start()).rejects.toThrow("port still bound");
			let settled = false;
			closing.then(() => {
				settled = true;
			});
			await Bun.sleep(0);
			expect(settled).toBe(false);
			release();
			await withTimeout(closing, 500, "first socket released");
			const rebound = await start();
			const last = rebound.close();
			release();
			await withTimeout(last, 500, "rebound socket released");
			expect(releases).toBe(2);
		},
	);

	test("Direct Sockets bind(0) omits localPort and surfaces openInfo.localPort", async () => {
		const seen: Array<Record<string, unknown>> = [];
		const prior = (globalThis as { UDPSocket?: unknown }).UDPSocket;
		// Mirrors WICG semantics: an explicit localPort of 0 is a TypeError, and
		// omitting it lets the OS pick a port reported on `opened`.
		(globalThis as { UDPSocket?: unknown }).UDPSocket = class {
			opened: Promise<{
				readable: ReadableStream<never>;
				writable: WritableStream<never>;
				localAddress?: string;
				localPort?: number;
			}>;
			constructor(options: Record<string, unknown>) {
				seen.push(options);
				if (options.localPort === 0) {
					throw new TypeError("localPort must be greater than zero");
				}
				this.opened = Promise.resolve({
					readable: new ReadableStream<never>(),
					writable: new WritableStream<never>(),
					localAddress: "127.0.0.1",
					localPort: options.localPort === undefined ? 51234 : 4433,
				});
			}
			async close(): Promise<void> {}
		};
		try {
			const ephemeral = await DirectSocketsUdpTransport.bind("127.0.0.1", 0);
			expect(seen.at(-1)).toEqual({ localAddress: "127.0.0.1" });
			expect(ephemeral.localPort).toBe(51234);
			await ephemeral.close();

			const fixed = await DirectSocketsUdpTransport.bind("127.0.0.1", 4433);
			expect(seen.at(-1)).toEqual({
				localAddress: "127.0.0.1",
				localPort: 4433,
			});
			expect(fixed.localPort).toBe(4433);
			await fixed.close();
		} finally {
			if (prior === undefined)
				(globalThis as { UDPSocket?: unknown }).UDPSocket = undefined;
			else (globalThis as { UDPSocket?: unknown }).UDPSocket = prior;
		}
	});

	test.skipIf(!wasmAvailable)(
		"injectable bind: datagram echo + live certHashBase64",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			const clientAddr = { address: "127.0.0.1", port: 5544 };

			const server = await createServer({
				host: "127.0.0.1",
				port: 4433,
				tls: { allowSelfSigned: true, commonName: "localhost" },
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: (session) => {
					session.onDatagram((d) => {
						void session.sendDatagram(d);
					});
				},
			});

			expect(server.certHashBase64.length).toBeGreaterThan(10);
			expect(server.address).toEqual({ host: "127.0.0.1", port: 4433 });
			expect(server.tlsSnapshot().defaultCertHashBase64).toBe(
				server.certHashBase64,
			);

			const { session: client, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				{ certHashBase64: server.certHashBase64 },
			);

			let dgram: Uint8Array | null = null;
			client.onDatagram((d) => {
				dgram = d.slice();
			});
			await client.sendDatagram(new TextEncoder().encode("pnp-dg"));

			await withTimeout(
				(async () => {
					while (dgram === null) await Bun.sleep(5);
				})(),
				3000,
				"datagram echo",
			);

			expect(new TextDecoder().decode(dgram as unknown as Uint8Array)).toBe(
				"pnp-dg",
			);

			clientMgr.close();
			await server.close();
			await server.close(); // idempotent
		},
	);

	test.skipIf(!wasmAvailable)(
		"a closed server still reports its certificate hash and TLS snapshot",
		async () => {
			const relay = new InMemoryRelay();
			const server = await createServer({
				port: 4433,
				tls: { allowSelfSigned: true },
				wasm,
				bind: async () => relay.a,
				onSession: () => {},
			});
			const hash = server.certHashBase64;
			const snapshot = server.tlsSnapshot();
			expect(Object.keys(snapshot).sort()).toEqual([
				"defaultCertHashBase64",
				"defaultCertPresent",
				"sniServerNames",
				"unknownSniPolicy",
			]);
			await server.close();
			expect(server.certHashBase64).toBe(hash);
			expect(server.tlsSnapshot()).toStrictEqual(snapshot);
		},
	);

	test.skipIf(!wasmAvailable)(
		"PEM path: atomic cert at construction; hash matches tlsSnapshot",
		async () => {
			const generated = JSON.parse(
				wasm.wt_generate_cert(
					"pnp.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as {
				certPem: string;
				keyPem: string;
				hashBase64: string;
				error?: string;
			};
			expect(generated.error).toBeUndefined();

			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4435 };

			const server = await createServer({
				host: "127.0.0.1",
				port: 4435,
				tls: {
					certPem: generated.certPem,
					keyPem: generated.keyPem,
				},
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: () => {},
			});

			expect(server.certHashBase64).toBe(generated.hashBase64);
			expect(server.tlsSnapshot().defaultCertHashBase64).toBe(
				generated.hashBase64,
			);

			const rotated = JSON.parse(
				wasm.wt_generate_cert(
					"rotated.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as { certPem: string; keyPem: string; hashBase64: string };

			await server.updateCert({
				certPem: rotated.certPem,
				keyPem: rotated.keyPem,
			});
			expect(server.certHashBase64).toBe(rotated.hashBase64);

			await server.close();
		},
	);

	test.skipIf(!wasmAvailable)(
		"SNI upsert/remove edit the map incrementally while traffic flows",
		async () => {
			const gen = (cn: string) =>
				JSON.parse(
					wasm.wt_generate_cert(cn, 14, Math.floor(Date.now() / 1000) - 3600),
				) as { certPem: string; keyPem: string; hashBase64: string };

			const server = await createServer({
				host: "127.0.0.1",
				port: 0,
				tls: {
					allowSelfSigned: true,
					commonName: "localhost",
					sni: (() => {
						const seed = gen("seed.example");
						return [
							{
								serverName: "seed.example",
								certPem: seed.certPem,
								keyPem: seed.keyPem,
							},
						];
					})(),
					unknownSniPolicy: "default",
				},
				wasm,
				bind: (host, port) => BunUdpTransport.bind(host, port),
				onSession: (session) => {
					session.onDatagram((d) => {
						void session.sendDatagram(d);
					});
				},
			});
			const pinnedHash = server.certHashBase64;

			const clientUdp = await BunUdpTransport.connect(
				"127.0.0.1",
				server.address.port,
			);
			const { session: client, manager: clientMgr } = await connectWasm(
				wasm,
				clientUdp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${server.address.port}`,
				{ certHashBase64: pinnedHash },
			);

			let echoes = 0;
			client.onDatagram(() => {
				echoes += 1;
			});

			const SENDS = 40;
			const traffic = (async () => {
				for (let n = 0; n < SENDS; n++) {
					await client.sendDatagram(new TextEncoder().encode(`load-${n}`));
					await Bun.sleep(2);
				}
			})();

			// Rotate the SNI map incrementally while the echo loop is mid-flight;
			// the sleeps keep the edits genuinely interleaved with the traffic
			// rather than collapsing into one microtask drain.
			const rotation = (async () => {
				for (const name of ["a.example", "b.example", "c.example"]) {
					const cert = gen(name);
					await server.upsertSniCert({
						serverName: name,
						certPem: cert.certPem,
						keyPem: cert.keyPem,
					});
					await Bun.sleep(10);
				}
			})();

			await Promise.all([traffic, rotation]);
			expect(server.tlsSnapshot().sniServerNames).toEqual([
				"a.example",
				"b.example",
				"c.example",
				"seed.example",
			]);

			// Re-upserting replaces in place rather than appending a duplicate.
			const replacement = gen("b.example");
			await server.upsertSniCert({
				serverName: "B.Example",
				certPem: replacement.certPem,
				keyPem: replacement.keyPem,
			});
			expect(server.tlsSnapshot().sniServerNames).toEqual([
				"a.example",
				"b.example",
				"c.example",
				"seed.example",
			]);

			await server.removeSniCert("a.example");
			// Native refuses an unknown name; wasm does too, and changes nothing.
			await expect(
				server.removeSniCert("never-added.example"),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			expect(server.tlsSnapshot().sniServerNames).toEqual([
				"b.example",
				"c.example",
				"seed.example",
			]);

			// None of the SNI edits disturbed the default cert clients pinned.
			expect(server.certHashBase64).toBe(pinnedHash);

			// The session kept echoing throughout the rotation.
			await withTimeout(
				(async () => {
					while (echoes < SENDS) await Bun.sleep(5);
				})(),
				5000,
				"echo traffic across SNI rotation",
			);

			// ...and still echoes once the rotation has settled.
			const before = echoes;
			await client.sendDatagram(new TextEncoder().encode("post-rotation"));
			await withTimeout(
				(async () => {
					while (echoes <= before) await Bun.sleep(5);
				})(),
				5000,
				"post-rotation echo",
			);

			clientMgr.close();
			clientUdp.close();
			await server.close();
		},
		// Generates four P-256 certs in wasm on top of a live handshake.
		20_000,
	);

	test.skipIf(!wasmAvailable)(
		"invalid SNI edits fail closed and leave the live map untouched",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4437 };
			const seed = JSON.parse(
				wasm.wt_generate_cert(
					"keep.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as { certPem: string; keyPem: string };

			const server = await createServer({
				host: "127.0.0.1",
				port: 4437,
				tls: {
					allowSelfSigned: true,
					sni: [
						{
							serverName: "keep.example",
							certPem: seed.certPem,
							keyPem: seed.keyPem,
						},
					],
				},
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: () => {},
			});

			await expect(
				server.upsertSniCert({
					serverName: "bad.example",
					certPem: "not-a-cert",
					keyPem: "not-a-key",
				}),
			).rejects.toThrow(/E_TLS/);
			expect(server.tlsSnapshot().sniServerNames).toEqual(["keep.example"]);

			await expect(
				server.updateTls({
					sniRemove: ["keep.example"],
					sniUpsert: [
						{
							serverName: "also-bad.example",
							certPem: "nope",
							keyPem: "nope",
						},
					],
				}),
			).rejects.toThrow(/E_TLS/);
			// The batch was rejected wholesale — the removal did not land either.
			expect(server.tlsSnapshot().sniServerNames).toEqual(["keep.example"]);

			await server.close();
		},
	);
	test.skipIf(!wasmAvailable)(
		"TLS configuration refusals carry the code of their cause",
		async () => {
			const relay = new InMemoryRelay();
			const base = {
				host: "127.0.0.1",
				wasm,
				bind: async () => relay.endpoint({ address: "127.0.0.1", port: 4441 }),
				onSession: () => {},
			};
			const gen = JSON.parse(
				wasm.wt_generate_cert(
					"codes.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as { certPem: string; keyPem: string };

			// Required material absent, and material that does not parse: E_TLS.
			await expect(
				createServer({ ...base, port: 4441, tls: {} }),
			).rejects.toMatchObject({ code: "E_TLS" });
			await expect(
				createServer({
					...base,
					port: 4441,
					tls: { certPem: "junk", keyPem: "junk" },
				}),
			).rejects.toMatchObject({ code: "E_TLS" });
			// A half-specified pair is a malformed request.
			await expect(
				createServer({
					...base,
					port: 4441,
					tls: { certPem: gen.certPem },
				}),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });

			const server = await createServer({
				...base,
				port: 4441,
				tls: { allowSelfSigned: true },
			});
			try {
				const update = (payload: object) =>
					server.updateTls(payload as never).catch((e: unknown) => e);
				const codeOf = (err: unknown) => (err as { code?: string }).code;
				expect(codeOf(await update({ certPem: "junk", keyPem: "junk" }))).toBe(
					"E_TLS",
				);
				expect(codeOf(await update({ certPem: gen.certPem }))).toBe(
					"E_INVALID_ARGUMENT",
				);
				expect(codeOf(await update({ unknownSniPolicy: "bogus" }))).toBe(
					"E_INVALID_ARGUMENT",
				);
				expect(codeOf(await update({ sniRemove: "a.example" }))).toBe(
					"E_INVALID_ARGUMENT",
				);
				expect(
					codeOf(
						await update({
							sniUpsert: [
								{ serverName: "", certPem: gen.certPem, keyPem: gen.keyPem },
							],
						}),
					),
				).toBe("E_INVALID_ARGUMENT");
			} finally {
				await server.close();
			}
			// A closed endpoint keeps its own code instead of reading as E_TLS.
			const closed = await server.updateTls({}).catch((e: unknown) => e);
			expect((closed as { code?: string }).code).toBe("E_SESSION_CLOSED");
		},
	);

	test.skipIf(!wasmAvailable)(
		"an SNI map over the entry cap is refused as E_LIMIT_EXCEEDED",
		async () => {
			const relay = new InMemoryRelay();
			const base = {
				host: "127.0.0.1",
				wasm,
				bind: async () => relay.endpoint({ address: "127.0.0.1", port: 4442 }),
				onSession: () => {},
			};
			const gen = JSON.parse(
				wasm.wt_generate_cert(
					"cap.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as { certPem: string; keyPem: string };
			const entries = (n: number) =>
				Array.from({ length: n }, (_, i) => ({
					serverName: `host${i}.example`,
					certPem: gen.certPem,
					keyPem: gen.keyPem,
				}));

			await expect(
				createServer({
					...base,
					port: 4442,
					tls: { allowSelfSigned: true, sni: entries(1025) },
				}),
			).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });

			const server = await createServer({
				...base,
				port: 4442,
				tls: { allowSelfSigned: true },
			});
			try {
				await expect(
					server.updateTls({ sni: entries(1025) }),
				).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });
				expect(server.tlsSnapshot().sniServerNames).toEqual([]);
			} finally {
				await server.close();
			}
		},
	);

	test("the module memo keeps successes and drops failures", async () => {
		// Exercises the loader's memo directly: wasm-dist/web is present in a
		// built checkout, so driving loadWasmWebModule() itself could never
		// reach the failure path.
		let attempts = 0;
		let fail = true;
		const load = memoizeSuccessfulLoad(async () => {
			attempts += 1;
			if (fail) throw new Error("transient");
			return "loaded";
		});

		await expect(load()).rejects.toThrow("transient");
		await expect(load()).rejects.toThrow("transient");
		// A failure must not be cached: each call retries.
		expect(attempts).toBe(2);

		fail = false;
		expect(await load()).toBe("loaded");
		expect(attempts).toBe(3);

		// A success IS cached: no further factory calls.
		expect(await load()).toBe("loaded");
		expect(attempts).toBe(3);

		// Concurrent callers share one in-flight attempt.
		fail = true;
		const retry = memoizeSuccessfulLoad(async () => {
			attempts += 1;
			throw new Error("transient");
		});
		const both = await Promise.allSettled([retry(), retry()]);
		expect(both.every((r) => r.status === "rejected")).toBe(true);
		expect(attempts).toBe(4);
	});

	test("resetWasmWebModuleLoaderForTests restores a fresh loader", async () => {
		resetWasmWebModuleLoaderForTests();
		const first = await loadWasmWebModule().catch(() => null);
		resetWasmWebModuleLoaderForTests();
		const second = await loadWasmWebModule().catch(() => null);
		// Whether or not wasm-dist/web is present, the reset must not throw and
		// must keep returning a consistent result.
		expect(first === null).toBe(second === null);
	});

	test.skipIf(!wasmAvailable)(
		"a rejected async onSession is reported, not left unhandled",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4439 };
			const clientAddr = { address: "127.0.0.1", port: 5549 };

			const server = await createServer({
				host: "127.0.0.1",
				port: 4439,
				tls: { allowSelfSigned: true, commonName: "localhost" },
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: async () => {
					throw new Error("handler blew up");
				},
			});

			const reported: unknown[] = [];
			server.unwrap().onCallbackError = (err) => {
				reported.push(err);
			};

			const { manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5549",
				"127.0.0.1:4439",
				{ certHashBase64: server.certHashBase64 },
			);

			await withTimeout(
				(async () => {
					while (reported.length === 0) await Bun.sleep(5);
				})(),
				5000,
				"async onSession rejection reported",
			);
			expect(String(reported[0])).toContain("handler blew up");

			clientMgr.close();
			await server.close();
		},
	);

	// The SNI name rules are shared with the native server through
	// crates/conformance/sni-server-names.json; these tests pin the public
	// surface (the same cases tls.test.ts pins for the native server).
	const duplicateDetail = (twin: string, name: string, normalized: string) =>
		new RegExp(
			`E_INVALID_ARGUMENT: .*duplicate serverName entry after normalization: "${twin}" conflicts with "${name}" as "${normalized}"`,
		);

	test.skipIf(!wasmAvailable)(
		"a name and its twin after normalization are refused in every entry point and change nothing",
		async () => {
			const gen = (cn: string) =>
				JSON.parse(
					wasm.wt_generate_cert(cn, 14, Math.floor(Date.now() / 1000) - 3600),
				) as { certPem: string; keyPem: string };
			const cert = gen("dup.example");
			const entry = (serverName: string) => ({
				serverName,
				certPem: cert.certPem,
				keyPem: cert.keyPem,
			});
			const relay = new InMemoryRelay();
			const base = {
				host: "127.0.0.1",
				wasm,
				bind: async () => relay.endpoint({ address: "127.0.0.1", port: 4451 }),
				onSession: () => {},
			};
			const name = "bücher.example";
			const twin = "xn--bcher-kva.example";
			const detail = duplicateDetail(twin, name, twin);

			await expect(
				createServer({
					...base,
					port: 4451,
					tls: { allowSelfSigned: true, sni: [entry(name), entry(twin)] },
				}),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });

			const server = await createServer({
				...base,
				port: 4451,
				tls: { allowSelfSigned: true, sni: [entry("keep.example")] },
			});
			const hash = server.certHashBase64;
			const untouched = () => {
				expect(server.tlsSnapshot().sniServerNames).toEqual(["keep.example"]);
				expect(server.certHashBase64).toBe(hash);
			};

			const cases: Array<[string, () => Promise<void>]> = [
				[
					"updateTls sni",
					() => server.updateTls({ sni: [entry(name), entry(twin)] }),
				],
				[
					"updateTls sniUpsert",
					() => server.updateTls({ sniUpsert: [entry(name), entry(twin)] }),
				],
				[
					"replaceSniCerts",
					() => server.replaceSniCerts([entry(name), entry(twin)]),
				],
				[
					"differently cased and dotted twin",
					() =>
						server.updateTls({
							sniUpsert: [entry("Foo.example"), entry(" foo.EXAMPLE. ")],
						}),
				],
			];
			for (const [label, run] of cases) {
				const error = await run().then(
					() => null,
					(e: unknown) => e as { code?: string; message?: string },
				);
				expect(error, label).not.toBeNull();
				expect(error?.code, label).toBe("E_INVALID_ARGUMENT");
				expect(error?.message, label).toMatch(
					label.startsWith("differently")
						? duplicateDetail(" foo.EXAMPLE. ", "Foo.example", "foo.example")
						: detail,
				);
				untouched();
			}

			// A refused batch applies none of its removals or upserts either.
			await expect(
				server.updateTls({
					sniRemove: ["keep.example"],
					sniUpsert: [entry("x.example"), entry("X.EXAMPLE")],
				}),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			untouched();
			await server.close();
		},
		15_000,
	);

	test.skipIf(!wasmAvailable)(
		"names are stored normalized and removal matches the normalized form",
		async () => {
			const cert = JSON.parse(
				wasm.wt_generate_cert(
					"norm.example",
					14,
					Math.floor(Date.now() / 1000) - 3600,
				),
			) as { certPem: string; keyPem: string };
			const entry = (serverName: string) => ({
				serverName,
				certPem: cert.certPem,
				keyPem: cert.keyPem,
			});
			const relay = new InMemoryRelay();
			const server = await createServer({
				host: "127.0.0.1",
				port: 4452,
				tls: { allowSelfSigned: true, sni: [entry("  Seed.EXAMPLE. ")] },
				wasm,
				bind: async () => relay.endpoint({ address: "127.0.0.1", port: 4452 }),
				onSession: () => {},
			});

			await server.upsertSniCert(entry("BÜCHER.Example"));
			await server.upsertSniCert(entry("*.Wild.EXAMPLE."));
			expect(server.tlsSnapshot().sniServerNames).toEqual([
				"*.wild.example",
				"seed.example",
				"xn--bcher-kva.example",
			]);

			// Upserting a differently spelled twin replaces the entry in place.
			await server.upsertSniCert(entry("xn--bcher-kva.example"));
			expect(server.tlsSnapshot().sniServerNames).toHaveLength(3);

			// Names native refuses are refused here, with the same detail.
			for (const [bad, detail] of [
				["bad name", /invalid serverName: bad name/],
				["", /serverName must be non-empty/],
				["*", /wildcard serverName must start with/],
				["*.com", /wildcard serverName must include at least two labels/],
				["a.*.x", /wildcard serverName must start with/],
				[
					"127.0.0.1",
					/serverName must be a DNS name, not an IP address: 127\.0\.0\.1/,
				],
				["a.123", /serverName must be a DNS name, not an IP address: a\.123/],
				["-a.example", /invalid serverName: -a\.example/],
				["a..example", /invalid serverName: a\.\.example/],
				[`${"a".repeat(64)}.example`, /invalid serverName: a{64}\.example/],
			] as const) {
				await expect(server.upsertSniCert(entry(bad))).rejects.toMatchObject({
					code: "E_INVALID_ARGUMENT",
					message: expect.stringMatching(detail),
				});
				await expect(server.removeSniCert(bad)).rejects.toMatchObject({
					code: "E_INVALID_ARGUMENT",
					message: expect.stringMatching(detail),
				});
			}
			expect(server.tlsSnapshot().sniServerNames).toHaveLength(3);

			await server.removeSniCert("bücher.EXAMPLE.");
			await server.updateTls({ sniRemove: ["*.WILD.example"] });
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);
			await expect(
				server.removeSniCert("xn--bcher-kva.example"),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			await expect(server.removeSniCert(" Missing.EXAMPLE. ")).rejects.toThrow(
				/unknown serverName entry: missing\.example$/,
			);
			await expect(
				server.updateTls({ sniRemove: ["BÜCHER.missing"] }),
			).rejects.toThrow(/unknown serverName entry: xn--bcher-kva\.missing$/);
			await server.close();
		},
		15_000,
	);

	test.skipIf(!wasmAvailable)(
		"a client's differently spelled name selects the normalized SNI certificate",
		async () => {
			const gen = (cn: string) =>
				JSON.parse(
					wasm.wt_generate_cert(cn, 14, Math.floor(Date.now() / 1000) - 3600),
				) as { certPem: string; keyPem: string; hashBase64: string };
			const exact = gen("exact.example");
			const wild = gen("wild.example");
			const server = await createServer({
				host: "127.0.0.1",
				port: 0,
				tls: {
					allowSelfSigned: true,
					commonName: "localhost",
					sni: [
						{ serverName: "bücher.example", ...pems(exact) },
						{ serverName: "*.Wild.Example", ...pems(wild) },
					],
				},
				wasm,
				bind: (host, port) => BunUdpTransport.bind(host, port),
				onSession: () => {},
			});

			for (const [authority, pinned] of [
				["xn--bcher-kva.example", exact],
				["XN--BCHER-KVA.EXAMPLE", exact],
				["api.WILD.example", wild],
			] as const) {
				const udp = await BunUdpTransport.connect(
					"127.0.0.1",
					server.address.port,
				);
				const { manager } = await withTimeout(
					connectWasm(
						wasm,
						udp,
						authority,
						"127.0.0.1:0",
						`127.0.0.1:${server.address.port}`,
						{ certHashBase64: pinned.hashBase64 },
					),
					8000,
					`connect as ${authority}`,
				);
				manager.close();
				udp.close();
			}
			await server.close();
		},
		30_000,
	);
});
