/**
 * A close info object takes `code` and `reason` on this package's own session
 * APIs and `closeCode` and `reason` on the W3C facades. The other API's
 * spelling used to be read as no code at all, so `close({ closeCode: 7 })` on
 * a session closed with 0. Our own APIs refuse an unknown key; the W3C
 * `close()` ignores one, as a W3C dictionary does (docs/PARITY_MATRIX.md).
 */
import { afterAll, describe, expect, test } from "bun:test";
import { connectWasm } from "../../src/wasm/api.js";
import { validateCloseInfo } from "../../src/shared/options/close-info.js";
import { connect, createServer, type ServerSession } from "../../src/index.js";
import { createServer as createWasmRootServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { WasmWebTransport } from "../../src/wasm/facade/wasm-webtransport.js";
import { wasmToWebTransportLike } from "../../src/wasm/facade/webtransport-like-wasm.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const WAIT_MS = 5000;
const generated = generateLocalhostCert();
if (!generated)
	throw new Error("openssl is required to generate a test certificate");
const cert = generated;
afterAll(() => cert.cleanup());

function refusal(call: () => unknown) {
	try {
		call();
		return "accepted";
	} catch (error) {
		const { code, message } = error as { code?: string; message?: string };
		return { code, message };
	}
}

const unknownKey = (key: string) => ({
	code: "E_INVALID_ARGUMENT",
	message: `E_INVALID_ARGUMENT: unknown close info key "${key}"`,
});

describe("close info keys", () => {
	test("our own spelling refuses an unknown key, the W3C spelling ignores one", () => {
		expect(refusal(() => validateCloseInfo({ closeCode: 7 }))).toEqual(
			unknownKey("closeCode"),
		);
		expect(
			refusal(() => validateCloseInfo({ code: 1, reason: "x", extra: 1 })),
		).toEqual(unknownKey("extra"));
		expect(refusal(() => validateCloseInfo({ code: 1, reason: "x" }))).toBe(
			"accepted",
		);
		expect(
			refusal(() => validateCloseInfo({ code: 7 }, false, "closeCode")),
		).toBe("accepted");
	});

	test("native ServerSession and ClientSession refuse the W3C spelling and stay open", async () => {
		let resolveSession!: (session: ServerSession) => void;
		const accepted = new Promise<ServerSession>((r) => {
			resolveSession = r;
		});
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (session) => resolveSession(session),
		});
		try {
			const client = await withTimeout(
				connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
				WAIT_MS,
				"connect",
			);
			const session = await withTimeout(accepted, WAIT_MS, "session");
			expect(refusal(() => session.close({ closeCode: 7 } as never))).toEqual(
				unknownKey("closeCode"),
			);
			expect(refusal(() => client.close({ closeCode: 7 } as never))).toEqual(
				unknownKey("closeCode"),
			);
			client.close({ code: 7, reason: "done" });
			expect(await withTimeout(session.closed, WAIT_MS, "closed")).toEqual({
				code: 7,
				reason: "done",
			});
		} finally {
			await server.close();
		}
	});

	test.skipIf(!wasmAvailable)(
		"wasm server and client sessions refuse the W3C spelling and stay open",
		async () => {
			const wasm = await loadWasmModule();
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			let resolveSession!: (session: {
				close(info?: unknown): void;
				closed: Promise<unknown>;
			}) => void;
			const accepted = new Promise<{
				close(info?: unknown): void;
				closed: Promise<unknown>;
			}>((r) => {
				resolveSession = r;
			});
			const server = await createWasmRootServer({
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: (session) => resolveSession(session),
			});
			try {
				const { session: client, manager } = await withTimeout(
					connectWasm(
						wasm,
						relay.endpoint({ address: "127.0.0.1", port: 5544 }),
						"localhost",
						"127.0.0.1:5544",
						"127.0.0.1:4433",
						{ certHashBase64: server.certHashBase64 },
					),
					WAIT_MS,
					"connect",
				);
				try {
					await withTimeout(client.ready, WAIT_MS, "ready");
					const session = await withTimeout(accepted, WAIT_MS, "session");
					expect(refusal(() => session.close({ closeCode: 7 }))).toEqual(
						unknownKey("closeCode"),
					);
					expect(
						refusal(() => client.close({ closeCode: 7 } as never)),
					).toEqual(unknownKey("closeCode"));
					client.close({ code: 7, reason: "done" });
					expect(await withTimeout(session.closed, WAIT_MS, "closed")).toEqual({
						code: 7,
						reason: "done",
					});
				} finally {
					manager.close();
				}
			} finally {
				await server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"the W3C close() ignores our own spelling, so the session closes with code 0",
		async () => {
			const wasm = await loadWasmModule();
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4434 };
			let resolveSession!: (session: { closed: Promise<unknown> }) => void;
			const accepted = new Promise<{ closed: Promise<unknown> }>((r) => {
				resolveSession = r;
			});
			const server = await createWasmRootServer({
				host: serverAddr.address,
				port: serverAddr.port,
				tls: { allowSelfSigned: true },
				wasm,
				bind: async () => relay.endpoint(serverAddr),
				onSession: (session) => resolveSession(session),
			});
			try {
				const { session, manager } = await withTimeout(
					connectWasm(
						wasm,
						relay.endpoint({ address: "127.0.0.1", port: 5545 }),
						"localhost",
						"127.0.0.1:5545",
						"127.0.0.1:4434",
						{ certHashBase64: server.certHashBase64 },
					),
					WAIT_MS,
					"connect",
				);
				try {
					const facade = new WasmWebTransport(session);
					await withTimeout(facade.ready, WAIT_MS, "ready");
					const serverSession = await withTimeout(accepted, WAIT_MS, "session");
					const like = wasmToWebTransportLike(facade);
					expect(refusal(() => like.close({ closeCode: 7 } as never))).toEqual(
						unknownKey("closeCode"),
					);
					facade.close({ code: 7 } as never);
					expect(
						await withTimeout(serverSession.closed, WAIT_MS, "closed"),
					).toEqual({ code: 0, reason: "" });
				} finally {
					manager.close();
				}
			} finally {
				await server.close();
			}
		},
	);
});
