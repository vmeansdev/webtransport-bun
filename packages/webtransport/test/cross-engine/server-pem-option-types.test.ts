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
let binds = 0;
let wasmReads = 0;
async function bind() {
	binds++;
	return relay.a;
}
type Entry =
	| typeof createServer
	| typeof createPortableServer
	| typeof createWasmPlugServer;
const calls: { fn: Entry; backend: unknown; tls: Record<string, unknown> }[] =
	[];
function invoke<T extends Entry>(fn: T, options: Parameters<T>[0]) {
	const actual = options as { backend?: string; tls: Record<string, unknown> };
	calls.push({ fn, backend: actual.backend, tls: { ...actual.tls } });
	return Reflect.apply(fn, undefined, [options]);
}
// Every case is refused before the module is touched.
const noWasm = new Proxy({} as WasmModule, {
	get() {
		wasmReads++;
		return undefined;
	},
});

const WRONG = [5, true, {}, [], () => {}, new Date(0), new ArrayBuffer(4)];

async function refusal(
	call: () => unknown,
	synchronous: boolean,
): Promise<WebTransportError> {
	let error: unknown;
	let started: unknown;
	let returned = false;
	let pending = false;
	try {
		const result = call();
		returned = true;
		pending = result instanceof Promise;
		started = await result;
	} catch (e) {
		error = e;
	}
	// A server that started anyway must not outlive the assertion.
	await (started as { close?: () => Promise<void> } | undefined)?.close?.();
	if (synchronous)
		expect(returned, "native PEM construction must throw synchronously").toBe(
			false,
		);
	else
		expect(pending, "asynchronous PEM validation must reject a Promise").toBe(
			true,
		);
	expect(error).toBeInstanceOf(WebTransportError);
	return error as WebTransportError;
}

const ENTRY_POINTS: Record<
	string,
	(serverTls: Record<string, unknown>) => unknown
> = {
	"root createServer": (serverTls) =>
		invoke(
			createServer,
			loose<ServerOptions>({
				host: "127.0.0.1",
				port: 0,
				tls: serverTls,
				onSession: () => {},
			}),
		),
	"wasm createServer": (serverTls) =>
		invoke(
			createWasmPlugServer,
			loose({
				port: 4433,
				tls: serverTls,
				wasm: noWasm,
				bind,
				onSession: () => {},
			}),
		),
	"/portable native": (serverTls) =>
		invoke(
			createPortableServer,
			loose({
				backend: "native",
				port: 0,
				tls: serverTls,
				onSession: () => {},
			}),
		),
	"/portable wasm": (serverTls) =>
		invoke(
			createPortableServer,
			loose({
				backend: "wasm",
				port: 4433,
				tls: serverTls,
				wasmModule: noWasm,
				wasmBind: bind,
				onSession: () => {},
			}),
		),
};

describe("server PEM option types", () => {
	const expected = [
		["root createServer", createServer, undefined],
		["wasm createServer", createWasmPlugServer, undefined],
		["/portable native", createPortableServer, "native"],
		["/portable wasm", createPortableServer, "wasm"],
	] as const;
	test("independent PEM route inventory", () => {
		expect(
			Object.keys(ENTRY_POINTS).sort(),
			"all four PEM entry points",
		).toEqual(expected.map(([entry]) => entry).sort());
	});
	for (const [entry, fn, backend] of expected) {
		test(`${entry} refuses a wrong-typed certPem, keyPem or caPem`, async () => {
			expect(
				WRONG.map((item) => Object.prototype.toString.call(item)),
				"all invalid PEM fixtures must execute",
			).toEqual([
				"[object Number]",
				"[object Boolean]",
				"[object Object]",
				"[object Array]",
				"[object Function]",
				"[object Date]",
				"[object ArrayBuffer]",
			]);
			const start = ENTRY_POINTS[entry];
			if (!start) throw Error("missing PEM route " + entry);
			const seen: string[] = [];
			for (const key of ["certPem", "keyPem", "caPem"]) {
				for (const value of WRONG) {
					calls.length = 0;
					const before = binds;
					const readsBefore = wasmReads;
					const error = await refusal(
						() => start({ ...tls, [key]: value }),
						entry === "root createServer",
					);
					expect(calls, "one PEM constructor call").toHaveLength(1);
					const actual = calls[0];
					expect(actual?.fn, "selected PEM constructor").toBe(fn);
					expect(actual?.backend, "selected PEM backend").toBe(backend);
					expect(actual?.tls[key], "actual rejected PEM value").toBe(value);
					expect(binds, "invalid PEM must not reach UDP bind").toBe(before);
					expect(wasmReads, "invalid PEM must not touch the WASM engine").toBe(
						readsBefore,
					);
					seen.push(
						key + ":" + WRONG.indexOf(actual?.tls[key] as typeof value),
					);
					expect(error.code).toBe(E_INVALID_ARGUMENT);
					expect(error.message).toBe(
						`E_INVALID_ARGUMENT: tls.${key} must be a string or Uint8Array`,
					);
				}
			}
			expect(seen, "all invalid PEM fixtures must execute").toEqual(
				["certPem", "keyPem", "caPem"].flatMap((key) =>
					[0, 1, 2, 3, 4, 5, 6].map((index) => key + ":" + index),
				),
			);
		});
	}
});
