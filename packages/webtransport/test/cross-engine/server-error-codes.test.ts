/**
 * Every synchronous createServer failure and every server TLS method failure
 * surfaces as a WebTransportError carrying its stable code, never as a raw
 * Node-API error with the code buried in the message.
 */

import { afterAll, describe, expect, it } from "bun:test";
import {
	createServer,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	type ServerOptions,
	type ServerTlsUpdate,
	WebTransportError,
	type WebTransportServer,
} from "../../src/index.js";
import type { WasmWebTransportServer } from "../../src/wasm/server/wasm-create-server.js";
import { generateCertForNames } from "../helpers/certs.js";

import { withTimeout } from "../helpers/harness.js";

const cert = generateCertForNames(["localhost", "127.0.0.1"]);
const ecCert = generateCertForNames(["localhost", "127.0.0.1"], 10, "ec");
if (!cert || !ecCert) throw new Error("failed to generate test certificates");
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };

afterAll(() => {
	cert.cleanup();
	ecCert.cleanup();
});

// Compile-time check: the native and wasm servers take the same update shape.
type WasmTlsUpdate = Parameters<WasmWebTransportServer["updateTls"]>[0];
export const nativeUpdateFitsWasm: WasmTlsUpdate = {} as ServerTlsUpdate;
export const wasmUpdateFitsNative: ServerTlsUpdate = {} as WasmTlsUpdate;

function syncError(fn: () => unknown): unknown {
	try {
		fn();
	} catch (err) {
		return err;
	}
	throw new Error("expected a synchronous throw");
}

async function tlsRejection(operation: Promise<unknown>): Promise<unknown> {
	return withTimeout(operation, 3000, "server TLS operation").then(
		() => {
			throw new Error("server TLS operation must reject, never fulfill");
		},
		(error: unknown) => error,
	);
}

function expectCode(err: unknown, code: ErrorCode): void {
	expect(err).toBeInstanceOf(WebTransportError);
	expect((err as WebTransportError).code).toBe(code);
}

function server(opts: Partial<ServerOptions> = {}): WebTransportServer {
	return createServer({
		host: "127.0.0.1",
		port: 0,
		tls,
		onSession: () => {},
		...opts,
	} as ServerOptions);
}

describe("createServer synchronous failures carry their code", () => {
	const badPorts: Array<[string, unknown]> = [
		["explicit undefined", undefined],
		["null", null],
		["a string", "4433"],
		["negative", -1],
		["fractional", 1.5],
		["above 65535", 70_000],
		["NaN", Number.NaN],
	];
	for (const [label, port] of badPorts) {
		it(`port ${label} is E_INVALID_ARGUMENT`, () => {
			const err = syncError(() => server({ port: port as number }));
			expectCode(err, E_INVALID_ARGUMENT);
		});
	}

	it("missing port is E_INVALID_ARGUMENT", () => {
		const err = syncError(() =>
			// @ts-expect-error Omit the key entirely to distinguish absence from explicit undefined.
			createServer({ host: "127.0.0.1", tls, onSession: () => {} }),
		);
		expectCode(err, E_INVALID_ARGUMENT);
	});

	it("a port already in use", async () => {
		const first = server();
		try {
			const err = syncError(() => server({ port: first.address.port }));
			expectCode(err, E_INTERNAL);
			expect((err as Error).message).toMatch(/server startup failed/);
		} finally {
			await first.close();
		}
	});

	it("junk certificate PEM is E_TLS", () => {
		const err = syncError(() =>
			server({ tls: { certPem: "junk", keyPem: "junk" } }),
		);
		expectCode(err, E_TLS);
	});

	it("a key that does not match the certificate is E_TLS", () => {
		const err = syncError(() =>
			server({ tls: { certPem: cert.certPem, keyPem: ecCert.keyPem } }),
		);
		expectCode(err, E_TLS);
	});

	it("server tls.caPem is E_UNSUPPORTED_ARGUMENT", () => {
		const err = syncError(() =>
			// @ts-expect-error ServerTlsOptions has no caPem; the runtime refuses it too.
			server({ tls: { ...tls, caPem: cert.certPem } }),
		);
		expectCode(err, E_UNSUPPORTED_ARGUMENT);
	});

	it("an invalid SNI serverName is E_INVALID_ARGUMENT", () => {
		const err = syncError(() =>
			server({
				tls: { ...tls, sni: [{ serverName: "*", ...tls }] },
			}),
		);
		expectCode(err, E_INVALID_ARGUMENT);
	});

	it("a duplicate SNI serverName is E_INVALID_ARGUMENT", () => {
		const err = syncError(() =>
			server({
				tls: {
					...tls,
					sni: [
						{ serverName: "A.test", ...tls },
						{ serverName: "a.test", ...tls },
					],
				},
			}),
		);
		expectCode(err, E_INVALID_ARGUMENT);
	});

	it("SNI entries without an explicit default certificate are E_INVALID_ARGUMENT", () => {
		const err = syncError(() =>
			server({
				tls: {
					certPem: "",
					keyPem: "",
					sni: [{ serverName: "a.test", ...tls }],
				},
			}),
		);
		expectCode(err, E_INVALID_ARGUMENT);
	});

	it("unusable material inside an SNI entry stays E_TLS", () => {
		const err = syncError(() =>
			server({
				tls: {
					...tls,
					sni: [{ serverName: "a.test", certPem: "junk", keyPem: "junk" }],
				},
			}),
		);
		expectCode(err, E_TLS);
	});

	it("a conflicting process-wide egressPacer is E_INVALID_ARGUMENT", () => {
		// The pacer is process-wide and first-wins, so this runs in a child.
		const index = new URL("../../src/index.ts", import.meta.url).href;
		const child = Bun.spawnSync(
			[
				process.execPath,
				"-e",
				`
const { createServer, WebTransportError } = await import(${JSON.stringify(index)});
const opts = { host: "127.0.0.1", port: 0, tls: { certPem: "", keyPem: "" }, onSession: () => {} };
const first = createServer({ ...opts, egressPacer: { pps: 1000 } });
try {
	createServer({ ...opts, egressPacer: { pps: 2000 } });
	console.log("result=accepted");
} catch (err) {
	console.log("result=" + (err instanceof WebTransportError) + ":" + err.code);
}
await first.close();
`,
			],
			{ stdout: "pipe", stderr: "pipe", timeout: 20_000 },
		);
		expect(child.exitCode).toBe(0);
		expect(child.stdout.toString().trim()).toBe(
			"result=true:E_INVALID_ARGUMENT",
		);
	});
});

describe("server TLS methods reject with their code", () => {
	it("updateCert with junk PEM", async () => {
		const s = server();
		try {
			const err = await tlsRejection(
				s.updateCert({ certPem: "junk", keyPem: "junk" }),
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_TLS);
		} finally {
			await s.close();
		}
	});

	it("updateTls with junk PEM", async () => {
		const s = server();
		try {
			const err = await tlsRejection(
				s.updateTls({ certPem: "junk", keyPem: "junk" }),
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_TLS);
		} finally {
			await s.close();
		}
	});

	it("replaceSniCerts and upsertSniCert with junk PEM", async () => {
		const s = server();
		try {
			const entry = { serverName: "a.test", certPem: "x", keyPem: "y" };
			for (const op of [
				() => s.replaceSniCerts([entry]),
				() => s.upsertSniCert(entry),
			]) {
				const err = await tlsRejection(op());
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(E_TLS);
			}
		} finally {
			await s.close();
		}
	});

	it("removeSniCert of an unknown name is E_INVALID_ARGUMENT", async () => {
		const s = server();
		try {
			const err = await tlsRejection(s.removeSniCert("nope.test"));
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
		} finally {
			await s.close();
		}
	});

	it("malformed SNI requests are E_INVALID_ARGUMENT", async () => {
		const s = server();
		try {
			const entry = { serverName: "a.test", ...tls };
			for (const op of [
				() => s.upsertSniCert({ ...entry, serverName: "*" }),
				() => s.removeSniCert("*"),
				() => s.replaceSniCerts([entry, { ...entry, serverName: "A.test" }]),
			]) {
				const err = await tlsRejection(op());
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
			}
		} finally {
			await s.close();
		}
	});

	it("an SNI map over the 1024 entry cap is E_LIMIT_EXCEEDED", async () => {
		const entries = Array.from({ length: 1025 }, (_, i) => ({
			serverName: `host${i}.test`,
			...tls,
		}));
		expectCode(
			syncError(() => server({ tls: { ...tls, sni: entries } })),
			E_LIMIT_EXCEEDED,
		);
		const s = server();
		try {
			await s.upsertSniCert({ serverName: "retained.test", ...tls });
			for (const op of [
				() => s.replaceSniCerts(entries),
				() => s.updateTls({ ...tls, sni: entries }),
			]) {
				const err = await tlsRejection(op());
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(E_LIMIT_EXCEEDED);
				expect(s.tlsSnapshot().sniServerNames).toEqual(["retained.test"]);
			}
		} finally {
			await s.close();
		}
	});

	it("a half-specified certPem/keyPem pair is E_INVALID_ARGUMENT", async () => {
		for (const half of [
			{ certPem: tls.certPem },
			{ keyPem: tls.keyPem },
			{ certPem: tls.certPem, keyPem: "" },
			{ certPem: "  ", keyPem: tls.keyPem },
		]) {
			for (const allowSelfSigned of [undefined, true]) {
				expectCode(
					syncError(() =>
						server({ tls: { ...half, allowSelfSigned } as never }),
					),
					E_INVALID_ARGUMENT,
				);
			}
		}
		const s = server();
		try {
			for (const op of [
				() => s.updateCert({ certPem: tls.certPem, keyPem: "" }),
				() => s.updateCert({ certPem: "", keyPem: tls.keyPem }),
				() => s.updateTls({ certPem: tls.certPem, keyPem: "" }),
				() => s.updateTls({ certPem: "", keyPem: tls.keyPem }),
			]) {
				const err = await tlsRejection(op());
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
			}
		} finally {
			await s.close();
		}
	});

	it("SNI management without an explicit default certificate is E_INVALID_ARGUMENT", async () => {
		const s = server({ tls: { certPem: "", keyPem: "" } });
		try {
			const err = await tlsRejection(
				s.upsertSniCert({ serverName: "a.test", ...tls }),
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
		} finally {
			await s.close();
		}
	});

	it("a refused updateTls patch applies nothing", async () => {
		const entry = { serverName: "a.test", ...tls };
		const s = server({
			tls: { ...tls, sni: [entry], unknownSniPolicy: "default" },
		});
		try {
			const refused: Array<[() => Promise<void>, ErrorCode]> = [
				[
					() =>
						s.updateTls({
							unknownSniPolicy: "reject",
							sniUpsert: [{ ...entry, serverName: "b.test" }],
							sniRemove: ["a.test", "missing.test"],
						}),
					E_INVALID_ARGUMENT,
				],
				[
					() =>
						s.updateTls({
							unknownSniPolicy: "reject",
							sniUpsert: [{ ...entry, serverName: "b.test", certPem: "junk" }],
						}),
					E_TLS,
				],
				[
					() =>
						s.updateTls({ unknownSniPolicy: "reject", certPem: tls.certPem }),
					E_INVALID_ARGUMENT,
				],
				[
					() =>
						s.updateTls({
							sniUpsert: Array.from({ length: 1024 }, (_, i) => ({
								serverName: `host${i}.test`,
								...tls,
							})),
						}),
					E_LIMIT_EXCEEDED,
				],
			];
			for (const [op, code] of refused) {
				const err = await tlsRejection(op());
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(code);
				expect(s.tlsSnapshot()).toEqual({
					sniServerNames: ["a.test"],
					unknownSniPolicy: "default",
				});
			}
		} finally {
			await s.close();
		}
	});

	it("updateTls SNI patches without an explicit default certificate need the pair", async () => {
		const s = server({ tls: { certPem: "", keyPem: "" } });
		try {
			for (const patch of [
				{ sni: [] },
				{ unknownSniPolicy: "default" as const },
				{ sniRemove: ["a.test"] },
			]) {
				const err = await tlsRejection(s.updateTls(patch));
				expect(err).toBeInstanceOf(WebTransportError);
				expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
			}
			await s.updateTls({
				...tls,
				sniUpsert: [{ serverName: "a.test", ...tls }],
			});
			expect(s.tlsSnapshot().sniServerNames).toEqual(["a.test"]);
		} finally {
			await s.close();
		}
	});

	it("updateTls with tls.caPem is E_UNSUPPORTED_ARGUMENT", async () => {
		const s = server();
		try {
			const err = await tlsRejection(
				s.updateTls({ ...tls, caPem: cert.certPem } as never),
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_UNSUPPORTED_ARGUMENT);
		} finally {
			await s.close();
		}
	});

	it("setUnknownSniPolicy with an unknown policy is E_INVALID_ARGUMENT", async () => {
		const s = server();
		try {
			const err = await tlsRejection(
				s.setUnknownSniPolicy("bogus" as "reject"),
			);
			expect(err).toBeInstanceOf(WebTransportError);
			expect((err as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
			// The policy in force is untouched.
			expect(s.tlsSnapshot().unknownSniPolicy).toBe("reject");
		} finally {
			await s.close();
		}
	});

	it("TLS methods on a closed server", async () => {
		const s = server();
		await s.close();
		const err = await tlsRejection(s.updateCert(tls));
		expect(err).toBeInstanceOf(WebTransportError);
		expect((err as WebTransportError).code).toBe("E_SESSION_CLOSED");
	});
});
