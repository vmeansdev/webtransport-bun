import { afterAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
	createServer as createRootServer,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ServerSession,
	WebTransportError,
} from "../../src/index.js";
import {
	type SessionWebStreams,
	sessionWebStreams,
} from "../../src/native/server/server-internals.js";
import type { PortableServerSession } from "../../src/portable.js";
import { createServer } from "../../src/portable.js";
import { connectWasm } from "../../src/wasm/api.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import {
	forEachWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../helpers/harness.js";
import { nextPort, openWTWithRetry } from "../helpers/network.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const srcDir = fileURLToPath(new URL("../../src/", import.meta.url));

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the native test certificate");
afterAll(() => cert.cleanup());
const nativeTls = { certPem: cert.certPem, keyPem: cert.keyPem };

async function settles(check: () => boolean, label: string): Promise<void> {
	const deadline = Date.now() + 15_000;
	while (!check()) {
		if (Date.now() > deadline) throw new Error(`timed out: ${label}`);
		Bun.gc(true);
		await Bun.sleep(25);
	}
}

// In its own frame, so no local keeps the stream reachable afterwards.
async function openAndDrop(open: SessionWebStreams): Promise<void> {
	const stream = await open.createBidirectionalStream();
	const writer = stream.writable.getWriter();
	await writer.write(Uint8Array.of(1));
	writer.releaseLock();
}

describe("portable createServer", () => {
	test("the portable module never statically imports node: builtins", () => {
		// It has to load inside a Chromium Isolated Web App, where `node:stream`
		// would blow up at parse time. The native adapter is behind a dynamic
		// import precisely so this stays true.
		const source = readFileSync(`${srcDir}portable.ts`, "utf8");
		const imports = new Bun.Transpiler({ loader: "ts" }).scanImports(source);
		expect(
			imports.filter(
				({ kind, path }) =>
					kind !== "dynamic-import" && path.startsWith("node:"),
			),
		).toEqual([]);
	});

	test("the native adapter is reached only through a dynamic import", () => {
		const source = readFileSync(`${srcDir}portable.ts`, "utf8");
		const imports = new Bun.Transpiler({ loader: "ts" }).scanImports(source);
		const native = imports.filter(({ path }) =>
			path.includes("portable-native"),
		);
		expect(native).toEqual([
			{ kind: "dynamic-import", path: "./portable/portable-native.js" },
		]);
	});

	test("echoes datagrams through the portable session surface on native", async () => {
		const port = nextPort(15600, 500);
		const server = await createServer({
			backend: "native",
			host: "127.0.0.1",
			port,
			tls: nativeTls,
			onSession: async (session: PortableServerSession) => {
				await forEachWithTimeout(
					session.incomingDatagrams(),
					5000,
					"portable server incoming datagram",
					async (d) => {
						await session.sendDatagram(d);
					},
				);
			},
		});

		try {
			expect(server.backend).toBe("native");
			expect(server.address.port).toBe(port);
			expect(server.certHashBase64).toBeUndefined();

			const wt = await openWTWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			const writer = wt.datagrams.writable.getWriter();
			const reader = wt.datagrams.readable.getReader();
			for (let i = 0; i < 20; i++) {
				await writer.write(Uint8Array.of(9, 9, 9));
			}
			const { value } = await readWithTimeout(
				reader,
				5000,
				"portable datagram echo",
			);
			expect(value).toEqual(Uint8Array.of(9, 9, 9));
			reader.releaseLock();
			writer.releaseLock();
			wt.close();
		} finally {
			await server.close();
		}
	});

	test("createBidirectionalStream yields Web Streams, not a Node duplex", async () => {
		const port = nextPort(16100, 500);
		let opened: PromiseWithResolvers<{
			readable: unknown;
			writable: unknown;
		}> | null = null;
		opened = Promise.withResolvers();

		const server = await createServer({
			backend: "native",
			host: "127.0.0.1",
			port,
			tls: nativeTls,
			onSession: async (session: PortableServerSession) => {
				const stream = await session.createBidirectionalStream();
				opened?.resolve(stream);
			},
		});

		try {
			const wt = await openWTWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			const stream = await withTimeout(
				opened.promise,
				5000,
				"portable stream open",
			);
			// The raw native Duplex exposes booleans on these two properties.
			expect(stream.readable).toBeInstanceOf(ReadableStream);
			expect(stream.writable).toBeInstanceOf(WritableStream);
			wt.close();
		} finally {
			await server.close();
		}
	});

	test("native streams opened for /portable free their slot when finished, and a dropped one is released by the collector", async () => {
		const opened = Promise.withResolvers<ServerSession>();
		const server = createRootServer({
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			onSession: (session) => opened.resolve(session),
		});
		const wt = await openWTWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{ tls: { insecureSkipVerify: true } },
		);
		const drain = async (
			reader: Parameters<typeof readWithTimeout<Uint8Array>>[0],
		) => {
			while (!(await readWithTimeout(reader, 5000, "client drain")).done) {}
		};
		void (async () => {
			const incoming = wt.incomingBidirectionalStreams.getReader();
			for (;;) {
				const next = await readWithTimeout(incoming, 15_000, "bidi").catch(
					() => null,
				);
				if (!next || next.done) return;
				const { readable, writable } = next.value;
				void drain(readable.getReader())
					.then(() => writable.close())
					.catch(() => {});
			}
		})();
		void (async () => {
			const incoming = wt.incomingUnidirectionalStreams.getReader();
			for (;;) {
				const next = await readWithTimeout(incoming, 15_000, "uni").catch(
					() => null,
				);
				if (!next || next.done) return;
				void drain(next.value.getReader()).catch(() => {});
			}
		})();
		try {
			const session = await withTimeout(opened.promise, 5000, "session");
			const open = sessionWebStreams(session);
			const metrics = () => session.metricsSnapshot();

			const bidi = await open.createBidirectionalStream();
			const writer = bidi.writable.getWriter();
			await writer.write(Uint8Array.of(1));
			await withTimeout(writer.close(), 5000, "bidi close");
			const reader = bidi.readable.getReader();
			expect(await readWithTimeout(reader, 5000, "bidi end")).toMatchObject({
				done: true,
			});
			await settles(() => metrics().streamsActive === 0, "bidi released");

			const uni = (await open.createUnidirectionalStream()).getWriter();
			await uni.write(Uint8Array.of(1));
			await withTimeout(uni.close(), 5000, "uni close");
			await settles(() => metrics().streamsActive === 0, "uni released");
			expect(metrics().streamsAbandoned).toBe(0);

			// A dropped one is the collector's, as for the root Node streams:
			// its slot comes back and it counts as abandoned, while the session
			// lives (until 1.0.0 the session held it to its end).
			await openAndDrop(open);
			await settles(
				() => metrics().streamsAbandoned === 1,
				"dropped stream collected",
			);
			await settles(() => metrics().streamsActive === 0, "slot released");
			session.close();
			await withTimeout(session.closed, 5000, "session closed");
			expect(metrics()).toMatchObject({
				streamsActive: 0,
				streamsAbandoned: 1,
			});
		} finally {
			wt.close();
			await server.close();
		}
	}, 30_000);

	test.skipIf(!wasmAvailable)(
		"the same echo handler runs unchanged on the wasm backend",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4711 };
			const clientAddr = { address: "127.0.0.1", port: 5711 };

			// Byte-for-byte the handler used against native above.
			const echo = async (session: PortableServerSession) => {
				await forEachWithTimeout(
					session.incomingDatagrams(),
					5000,
					"portable server incoming datagram",
					async (d) => {
						await session.sendDatagram(d);
					},
				);
			};

			const server = await createServer({
				backend: "wasm",
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasmModule: wasm,
				wasmBind: async () => relay.endpoint(serverAddr),
				onSession: echo,
			});

			try {
				expect(server.backend).toBe("wasm");
				expect(server.certHashBase64).toMatch(/^[a-zA-Z0-9+/]{43}=$/);

				const { session, manager } = await connectWasm(
					wasm,
					relay.endpoint(clientAddr),
					"localhost",
					`${clientAddr.address}:${clientAddr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				);
				await withTimeout(session.ready, 5000, "portable ready");

				const echoed = Promise.withResolvers<Uint8Array>();
				session.onDatagram((d) => echoed.resolve(d.slice()));
				await session.sendDatagram(Uint8Array.of(7, 7, 7));

				await expect(
					withTimeout(echoed.promise, 5000, "wasm portable datagram echo"),
				).resolves.toEqual(Uint8Array.of(7, 7, 7));

				await manager.close();
			} finally {
				await server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"wasmOptions reach the wasm server sessions",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4721 };
			const clientAddr = { address: "127.0.0.1", port: 5721 };
			const seen = Promise.withResolvers<unknown>();

			const server = await createServer({
				backend: "wasm",
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasmModule: wasm,
				wasmBind: async () => relay.endpoint(serverAddr),
				wasmOptions: { strictW3CErrors: true },
				onSession: async (session) => {
					// An invalid stream option fails validation before any
					// stream opens; strict mode names it like a browser would.
					seen.resolve(
						await session
							.createBidirectionalStream({
								waitUntilAvailable: "yes" as unknown as boolean,
							})
							.catch((e: unknown) => e),
					);
				},
			});

			try {
				const { session, manager } = await connectWasm(
					wasm,
					relay.endpoint(clientAddr),
					"localhost",
					`${clientAddr.address}:${clientAddr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				);
				await withTimeout(session.ready, 5000, "portable ready");
				const err = await withTimeout(
					seen.promise,
					5000,
					"wasm portable session error",
				);
				expect(err).toBeInstanceOf(WebTransportError);
				expect(err).toMatchObject({
					code: "E_INVALID_ARGUMENT",
					name: "TypeError",
				});
				await manager.close();
			} finally {
				await server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"invalid wasmOptions fail createServer on the wasm backend",
		async () => {
			const relay = new InMemoryRelay();
			const err = await createServer({
				backend: "wasm",
				host: "127.0.0.1",
				port: 4731,
				tls: { allowSelfSigned: true },
				wasmModule: wasm,
				wasmBind: async () =>
					relay.endpoint({ address: "127.0.0.1", port: 4731 }),
				wasmOptions: { datagramsReadableType: "bogus" as "default" },
				onSession: () => {},
			}).catch((e: unknown) => e);
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({ code: "E_INVALID_ARGUMENT" });
		},
	);

	// The portable log contract: one event shape on both backends.
	const expectPortableLogShape = (event: Record<string, unknown>) => {
		expect(typeof event.type).toBe("string");
		expect(event.type).not.toBe("");
		expect(
			["debug", "info", "warn", "error"].some((level) => level === event.level),
		).toBe(true);
		expect(typeof event.msg).toBe("string");
		expect(event.msg).not.toBe("");
	};

	test("log events carry type, level and msg on native", async () => {
		const events: Record<string, unknown>[] = [];
		const server = await createServer({
			backend: "native",
			host: "127.0.0.1",
			port: 0,
			tls: nativeTls,
			log: (event) => events.push(event),
			onSession: () => {},
		});
		try {
			const wt = await openWTWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{ tls: { insecureSkipVerify: true } },
			);
			const deadline = Date.now() + 5000;
			while (events.length === 0 && Date.now() < deadline) {
				await Bun.sleep(25);
			}
			wt.close();
			expect(events.length).toBeGreaterThan(0);
			for (const event of events) {
				expectPortableLogShape(event);
				expect(event.type).toBe("log");
			}
		} finally {
			await server.close();
		}
	});

	test.skipIf(!wasmAvailable)(
		"log events carry type, level and msg on wasm",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4741 };
			const clientAddr = { address: "127.0.0.1", port: 5741 };
			const events: Record<string, unknown>[] = [];
			const server = await createServer({
				backend: "wasm",
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasmModule: wasm,
				wasmBind: async () => relay.endpoint(serverAddr),
				log: (event) => events.push(event),
				onSession: () => {},
			});
			try {
				const { session, manager } = await connectWasm(
					wasm,
					relay.endpoint(clientAddr),
					"localhost",
					`${clientAddr.address}:${clientAddr.port}`,
					`${serverAddr.address}:${serverAddr.port}`,
					{ certHashBase64: server.certHashBase64 },
				);
				await withTimeout(session.ready, 5000, "portable ready");
				const deadline = Date.now() + 5000;
				while (
					!events.some((e) => e.type === "session_established") &&
					Date.now() < deadline
				) {
					await Bun.sleep(25);
				}
				await manager.close();
				const established = events.find(
					(e) => e.type === "session_established",
				);
				expect(established?.level).toBe("info");
				expect(established?.msg).toContain("session_established");
				for (const event of events) expectPortableLogShape(event);
			} finally {
				await server.close();
			}
		},
	);

	test("refuses a backend that is neither native nor wasm instead of starting native", async () => {
		for (const backend of ["quic", "", "Native", 1, null]) {
			const err = await createServer({
				backend: backend as never,
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: cert.certPem, keyPem: cert.keyPem },
				onSession: () => {},
			}).catch((e: unknown) => e);
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({
				code: "E_INVALID_ARGUMENT",
				message:
					backend === null
						? "E_INVALID_ARGUMENT: backend must not be null"
						: `E_INVALID_ARGUMENT: backend must be "native" or "wasm", got ${JSON.stringify(backend)}`,
			});
		}
	});

	for (const backend of ["native", "wasm"] as const) {
		test.skipIf(backend === "wasm" && !wasmAvailable)(
			`refuses allowSelfSigned together with a PEM pair on the ${backend} backend`,
			async () => {
				const relay = new InMemoryRelay();
				for (const pem of [nativeTls, { certPem: cert.certPem }]) {
					const err = await createServer({
						backend,
						host: "127.0.0.1",
						port: backend === "wasm" ? 4490 : 0,
						tls: { ...pem, allowSelfSigned: true },
						...(backend === "wasm"
							? {
									wasmModule: wasm,
									wasmBind: async () =>
										relay.endpoint({ address: "127.0.0.1", port: 4490 }),
								}
							: {}),
						onSession: () => {},
					}).then(
						(server) => {
							void server.close();
							return null;
						},
						(e: unknown) => e,
					);
					expect(err).toBeInstanceOf(WebTransportError);
					expect(err).toMatchObject({
						code: "E_INVALID_ARGUMENT",
						message:
							"E_INVALID_ARGUMENT: portable createServer: tls.allowSelfSigned cannot be combined with tls.certPem/tls.keyPem",
					});
				}
			},
		);
	}

	test("rejects wasm-only allowSelfSigned on the native backend", async () => {
		const err = await createServer({
			backend: "native",
			port: 0,
			tls: { allowSelfSigned: true },
			onSession: () => {},
		}).catch((e: unknown) => e);
		expect(err).toBeInstanceOf(WebTransportError);
		expect(err).toMatchObject({ code: E_UNSUPPORTED_ARGUMENT });
		expect((err as Error).message).toMatch(/wasm-only/);
	});

	test("requires a certificate on the native backend instead of generating one", async () => {
		for (const [tls, code] of [
			[{}, E_TLS],
			[{ certPem: "", keyPem: "" }, E_TLS],
			// Half a pair is a malformed request, not missing material.
			[{ certPem: cert.certPem }, "E_INVALID_ARGUMENT"],
			[{ keyPem: cert.keyPem }, "E_INVALID_ARGUMENT"],
		] as const) {
			const err = await createServer({
				backend: "native",
				host: "127.0.0.1",
				port: 0,
				tls,
				onSession: () => {},
			}).catch((e: unknown) => e);
			expect(err).toBeInstanceOf(WebTransportError);
			expect(err).toMatchObject({ code });
		}
	});
});
