/**
 * A server PEM field (`tls.certPem`, `tls.keyPem`, `tls.caPem`) that is neither
 * a string nor a `Uint8Array` is `E_INVALID_ARGUMENT` naming the key on every
 * server entry point, before anything is bound: never a raw `TypeError` from
 * the PEM decoder, and never accepted because the value is not PEM text.
 */

import { afterAll, describe, expect, jest, test } from "bun:test";
import { MessageChannel } from "node:worker_threads";
import {
	createServer,
	E_INVALID_ARGUMENT,
	type ServerOptions,
	WebTransportError,
} from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { withTimeout } from "../helpers/harness.js";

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

const DEADLINE = 2000;

async function closeUnexpected(server: unknown, limit: number) {
	const closing = (
		server as { close?: () => Promise<void> } | undefined
	)?.close?.();
	if (closing) await withTimeout(closing, limit, "unexpected PEM server close");
}

async function refusal(
	call: () => unknown,
	synchronous: boolean,
	limit = DEADLINE,
): Promise<WebTransportError> {
	let error: unknown;
	let returned = false;
	let pending = false;
	let result: unknown;
	try {
		result = call();
		returned = true;
		pending = result instanceof Promise;
	} catch (e) {
		error = e;
	}
	if (returned) {
		const outcome = Promise.resolve(result).then(
			(server) => ({ server }),
			(reason: unknown) => ({ reason }),
		);
		const observed = await withTimeout(outcome, limit, "PEM constructor", {
			onTimeout: () =>
				outcome.then((late) =>
					"server" in late ? closeUnexpected(late.server, limit) : undefined,
				),
		});
		if ("server" in observed) await closeUnexpected(observed.server, limit);
		else error = observed.reason;
	}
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

// Intercept the JS-to-native boundary before the Rust constructor can bind.
// A valid request on each native route proves it reaches this exact observer.
async function withNativeProbe(check: (count: () => number) => Promise<void>) {
	const native = getNativeOrThrow();
	const original = native.ServerHandle;
	let entries = 0;
	try {
		native.ServerHandle = new Proxy(original, {
			construct() {
				entries++;
				throw new Error("native PEM entry intercepted");
			},
		});
		await check(() => entries);
	} finally {
		native.ServerHandle = original;
	}
}

// Drain promise reactions without advancing the simulated deadline.
function flush() {
	return new Promise<void>((resolve) => {
		const { port1, port2 } = new MessageChannel();
		port1.once("message", () => {
			port1.close();
			port2.close();
			resolve();
		});
		port2.postMessage(null);
	});
}

async function checkDeadline(call: () => Promise<unknown>, label: string) {
	jest.useFakeTimers();
	try {
		const states: unknown[] = [];
		void refusal(call, false, 25).then(
			() => states.push("resolved"),
			(error: unknown) => states.push(error),
		);
		await flush();
		jest.advanceTimersByTime(24);
		await flush();
		expect(states, `${label} expired early`).toEqual([]);
		jest.advanceTimersByTime(1);
		await flush();
		expect(states, `${label} did not fail at deadline`).toHaveLength(1);
		expect(states[0]).toBeInstanceOf(Error);
		expect((states[0] as Error).message).toBe(`timeout after 25ms: ${label}`);
	} finally {
		jest.useRealTimers();
	}
}

test("PEM construction deadline cleans up a late success", async () => {
	const open = Promise.withResolvers<unknown>();
	let count = 0;
	await checkDeadline(() => open.promise, "PEM constructor");
	open.resolve({
		async close() {
			count++;
		},
	});
	await flush();
	expect(count, "late constructor must release once").toBe(1);
});

test("PEM cleanup deadline rejects a stalled close", async () => {
	const finish = Promise.withResolvers<void>();
	let count = 0;
	try {
		await checkDeadline(
			() =>
				Promise.resolve({
					close() {
						count++;
						return finish.promise;
					},
				}),
			"unexpected PEM server close",
		);
		expect(count).toBe(1);
	} finally {
		finish.resolve();
	}
});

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
			const verify = async (count?: () => number) => {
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
						if (count)
							expect(
								count(),
								"invalid PEM must not reach native constructor",
							).toBe(0);
						expect(calls, "one PEM constructor call").toHaveLength(1);
						const actual = calls[0];
						expect(actual?.fn, "selected PEM constructor").toBe(fn);
						expect(actual?.backend, "selected PEM backend").toBe(backend);
						expect(actual?.tls[key], "actual rejected PEM value").toBe(value);
						expect(binds, "invalid PEM must not reach UDP bind").toBe(before);
						expect(
							wasmReads,
							"invalid PEM must not touch the WASM engine",
						).toBe(readsBefore);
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
				if (count) {
					await expect(
						withTimeout(
							Promise.resolve().then(() => start(tls)),
							DEADLINE,
							"valid native PEM control",
						),
					).rejects.toThrow("native PEM entry intercepted");
					expect(count(), "valid PEM reaches native constructor once").toBe(1);
				}
			};
			if (entry === "root createServer" || backend === "native")
				await withNativeProbe(verify);
			else await verify();
		});
	}
});
