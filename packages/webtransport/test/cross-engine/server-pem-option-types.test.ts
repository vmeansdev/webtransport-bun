/**
 * A server PEM field (`tls.certPem`, `tls.keyPem`, `tls.caPem`) that is neither
 * a string nor a `Uint8Array` is `E_INVALID_ARGUMENT` naming the key on every
 * server entry point, before anything is bound: never a raw `TypeError` from
 * the PEM decoder, and never accepted because the value is not PEM text.
 */

import { afterAll, describe, expect, test } from "bun:test";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import {
	createServer,
	E_INVALID_ARGUMENT,
	type ServerOptions,
	WebTransportError,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
const loose = <T>(value: unknown): T => value as T;
const relay = new InMemoryRelay();
// Every case is refused before the module is touched.
const noWasm = {} as WasmModule;

const WRONG = [5, true, {}, [], () => {}, new Date(0), new ArrayBuffer(4)];

async function refusal(call: () => unknown): Promise<WebTransportError> {
	let error: unknown;
	let started: unknown;
	try {
		started = await call();
	} catch (e) {
		error = e;
	}
	// A server that started anyway must not outlive the assertion.
	await (started as { close?: () => Promise<void> } | undefined)?.close?.();
	expect(error).toBeInstanceOf(WebTransportError);
	return error as WebTransportError;
}

const ENTRY_POINTS: Record<
	string,
	(serverTls: Record<string, unknown>) => unknown
> = {
	"root createServer": (serverTls) =>
		createServer(
			loose<ServerOptions>({
				host: "127.0.0.1",
				port: 0,
				tls: serverTls,
				onSession: () => {},
			}),
		),
	"wasm createServer": (serverTls) =>
		createWasmPlugServer(
			loose({
				port: 4433,
				tls: serverTls,
				wasm: noWasm,
				bind: async () => relay.a,
				onSession: () => {},
			}),
		),
	"/portable native": (serverTls) =>
		createPortableServer(
			loose({
				backend: "native",
				port: 0,
				tls: serverTls,
				onSession: () => {},
			}),
		),
	"/portable wasm": (serverTls) =>
		createPortableServer(
			loose({
				backend: "wasm",
				port: 4433,
				tls: serverTls,
				wasmModule: noWasm,
				wasmBind: async () => relay.a,
				onSession: () => {},
			}),
		),
};

describe("server PEM option types", () => {
	for (const [entry, start] of Object.entries(ENTRY_POINTS)) {
		test(`${entry} refuses a wrong-typed certPem, keyPem or caPem`, async () => {
			for (const key of ["certPem", "keyPem", "caPem"]) {
				for (const value of WRONG) {
					const error = await refusal(() => start({ ...tls, [key]: value }));
					expect(error.code).toBe(E_INVALID_ARGUMENT);
					expect(error.message).toBe(
						`E_INVALID_ARGUMENT: tls.${key} must be a string or Uint8Array`,
					);
				}
			}
		});
	}
});
