/**
 * `tls.serverName` is the client's SNI override and nothing on a server: the
 * root `createServer` and the server's `updateTls()` refuse it with
 * `E_UNSUPPORTED_ARGUMENT`, as they refuse `tls.caPem`, instead of accepting a
 * field that has never had an effect. The `/wasm` server and `/portable` refuse
 * both the same way, though neither declares them.
 */

import { afterAll, describe, expect, test } from "bun:test";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import {
	connect,
	createServer,
	E_UNSUPPORTED_ARGUMENT,
	type LogEvent,
	type ServerOptions,
	WebTransportError,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateCertForNames } from "../helpers/certs.js";
import { withTimeout } from "../helpers/harness.js";

const cert = generateCertForNames(["localhost", "127.0.0.1"]);
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
const loose = <T>(value: unknown): T => value as T;

async function caught(call: () => unknown): Promise<WebTransportError> {
	let error: unknown;
	try {
		await call();
	} catch (e) {
		error = e;
	}
	expect(error).toBeInstanceOf(WebTransportError);
	return error as WebTransportError;
}

const MESSAGE =
	"E_UNSUPPORTED_ARGUMENT: tls.serverName is client-only (the SNI a client sends); a server selects certificates by SNI through tls.sni";

describe("server tls.serverName", () => {
	test("createServer refuses it", async () => {
		const error = await caught(() =>
			createServer(
				loose<ServerOptions>({
					port: 0,
					host: "127.0.0.1",
					tls: { ...tls, serverName: "localhost" },
					onSession: () => {},
				}),
			),
		);
		expect(error.code).toBe(E_UNSUPPORTED_ARGUMENT);
		expect(error.message).toBe(MESSAGE);
	});

	test("updateTls refuses it and changes nothing", async () => {
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls,
			onSession: () => {},
		});
		try {
			const error = await caught(() =>
				server.updateTls(loose({ ...tls, serverName: "localhost" })),
			);
			expect(error.code).toBe(E_UNSUPPORTED_ARGUMENT);
			expect(error.message).toBe(
				"E_UNSUPPORTED_ARGUMENT: serverName is client-only (the SNI a client sends); a server selects certificates by SNI through sni",
			);
			expect(server.tlsSnapshot().sniServerNames).toEqual([]);
		} finally {
			await server.close();
		}
	});

	test("the client keeps it as its SNI override", async () => {
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls,
			onSession: () => {},
		});
		try {
			const session = await withTimeout(
				connect(`https://127.0.0.1:${server.address.port}/`, {
					tls: { caPem: cert.certPem, serverName: "localhost" },
				}),
				10_000,
				"connect with a serverName override",
			);
			await withTimeout(session.ready, 5000, "session ready");
			session.close();
		} finally {
			await server.close();
		}
	});

	test("/portable and the /wasm server refuse it, and tls.caPem, as native does", async () => {
		const relay = new InMemoryRelay();
		for (const backend of ["native", "wasm"] as const) {
			const error = await caught(() =>
				createPortableServer(
					loose({
						backend,
						port: 0,
						tls: { ...tls, serverName: "localhost" },
						onSession: () => {},
					}),
				),
			);
			expect(error.code).toBe(E_UNSUPPORTED_ARGUMENT);
			expect(error.message).toBe(MESSAGE);
			const caPem = await caught(() =>
				createPortableServer(
					loose({
						backend,
						port: 0,
						tls: { ...tls, caPem: cert.certPem },
						onSession: () => {},
					}),
				),
			);
			expect(caPem.code).toBe(E_UNSUPPORTED_ARGUMENT);
			expect(caPem.message).toBe(
				"E_UNSUPPORTED_ARGUMENT: server tls.caPem is not supported yet",
			);
		}
		const error = await caught(() =>
			createWasmPlugServer(
				loose({
					port: 4433,
					tls: { ...tls, serverName: "localhost" },
					wasm: {} as WasmModule,
					bind: async () => relay.a,
					onSession: () => {},
				}),
			),
		);
		expect(error.code).toBe(E_UNSUPPORTED_ARGUMENT);
		expect(error.message).toBe(
			"E_UNSUPPORTED_ARGUMENT: tls.serverName is client-only (the SNI a client sends); a server selects certificates by SNI through tls.sni",
		);
	});
});

describe("LogEvent", () => {
	test("has no data field: no producer ever set one", () => {
		const event: LogEvent = { level: "info", msg: "x" };
		// @ts-expect-error LogEvent.data was removed.
		const withData: LogEvent = { level: "info", msg: "x", data: {} };
		expect(Object.keys(event)).toEqual(["level", "msg"]);
		expect(withData.msg).toBe("x");
	});
});
