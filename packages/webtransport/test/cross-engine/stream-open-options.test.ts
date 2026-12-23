/**
 * Stream-open options. The session APIs (native `ClientSession` and
 * `ServerSession`, wasm `WasmSession` and `WasmServerSession`, the `/portable`
 * server session) are this package's own: their one option is
 * `waitUntilAvailable` (none on the raw `WasmSession`), and any other key,
 * `sendOrder` included, is `E_INVALID_ARGUMENT`. The W3C facades convert
 * `sendOrder` as WebIDL `long long` does, without `[EnforceRange]`.
 */

import { afterAll, describe, expect, spyOn, test } from "bun:test";
import {
	connect,
	createServer as createNativeServer,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import type { NativeStreamOpener } from "../../src/native/addon-types.js";
import type { NativeFailure } from "../../src/native/native-failure.js";
import {
	adoptOpenedStream,
	openNativeStream,
} from "../../src/native/streams/stream-open.js";
import {
	SendScheduler,
	webIdlLongLong,
} from "../../src/shared/send-scheduler.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { createServer as createWasmServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { sleep, withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";
import { nextRelayPort } from "../helpers/network.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const generated = generateLocalhostCert();
if (!generated) throw new Error("failed to generate the test certificate");
const cert = generated;
afterAll(() => cert.cleanup());
const wasm = wasmAvailable ? await loadWasmModule() : null;
const WAIT_MS = 5000;

type Opener = {
	createBidirectionalStream(options?: unknown): unknown;
	createUnidirectionalStream(options?: unknown): unknown;
};

async function outcome(call: () => unknown) {
	try {
		const value = await withTimeout(Promise.resolve(call()), WAIT_MS, "open");
		if (!value || typeof value !== "object") return "missing stream";
		(value as { destroy?: () => void }).destroy?.();
		return "opened";
	} catch (error) {
		return error instanceof WebTransportError
			? error.message
			: `${(error as Error).name}: ${(error as Error).message}`;
	}
}

const BAD_OPTIONS: [string, unknown][] = [
	["sendOrder", { sendOrder: 1 }],
	["misspelt key", { sendorder: 1 }],
	["sendGroup", { sendGroup: null }],
	["a number", 5],
];

async function refusals(session: Opener, keys: string[]) {
	const out: Record<string, string> = {};
	for (const [label, options] of BAD_OPTIONS) {
		for (const kind of ["bidi", "uni"] as const) {
			out[`${kind} ${label}`] = await outcome(() =>
				kind === "bidi"
					? session.createBidirectionalStream(options)
					: session.createUnidirectionalStream(options),
			);
		}
	}
	const unknown = (key: string) =>
		`E_INVALID_ARGUMENT: unknown option "${key}"`;
	const expected: Record<string, string> = {};
	for (const kind of ["bidi", "uni"]) {
		expected[`${kind} sendOrder`] = unknown("sendOrder");
		expected[`${kind} misspelt key`] = unknown("sendorder");
		expected[`${kind} sendGroup`] = unknown("sendGroup");
		expected[`${kind} a number`] =
			"E_INVALID_ARGUMENT: options must be an object";
	}
	expect(out).toEqual(expected);
	if (keys.includes("waitUntilAvailable")) {
		expect(
			await outcome(() =>
				session.createBidirectionalStream({ waitUntilAvailable: true }),
			),
		).toBe("opened");
		expect(
			await outcome(() =>
				session.createUnidirectionalStream({ waitUntilAvailable: true }),
			),
		).toBe("opened");
	}
}

async function nativePair() {
	const sessions: Opener[] = [];
	const server = createNativeServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s) => {
			sessions.push(s as unknown as Opener);
		},
	});
	const client = await connect(`https://127.0.0.1:${server.address.port}`, {
		tls: { insecureSkipVerify: true },
	});
	const deadline = Date.now() + WAIT_MS;
	while (sessions.length === 0 && Date.now() < deadline) await sleep(5);
	return {
		client,
		server: sessions[0] as Opener,
		close: async () => {
			client.close();
			await withTimeout(server.close(), WAIT_MS, "server close");
		},
	};
}

async function wasmPair() {
	if (!wasm) throw new Error("wasm pkg unavailable");
	const relay = new InMemoryRelay();
	const sessions: Opener[] = [];
	const serverAddr = { address: "127.0.0.1", port: nextRelayPort(9100, 1000) };
	const server = await createWasmServer({
		host: serverAddr.address,
		port: serverAddr.port,
		tls: { allowSelfSigned: true },
		wasm,
		bind: async () => relay.endpoint(serverAddr),
		onSession: (s) => {
			sessions.push(s as unknown as Opener);
		},
	});
	const addr = { address: "127.0.0.1", port: nextRelayPort(8100, 1000) };
	const { session, manager } = await connectWasm(
		wasm,
		relay.endpoint(addr),
		"localhost",
		`${addr.address}:${addr.port}`,
		`${serverAddr.address}:${serverAddr.port}`,
		{ certHashBase64: server.certHashBase64 },
	);
	const deadline = Date.now() + WAIT_MS;
	while (sessions.length === 0 && Date.now() < deadline) await sleep(5);
	return {
		client: session,
		server: sessions[0] as Opener,
		facade: new WasmWebTransport(session),
		close: async () => {
			manager.close();
			await withTimeout(server.close(), WAIT_MS, "server close");
		},
	};
}

const watch = { reportRefusals: <T>(opening: Promise<T>) => opening };

/** A native handle whose plain opens are refused with `refusal`, and whose
 * waiting opens succeed. */
function opener(refusal?: NativeFailure) {
	const calls: string[] = [];
	const stream = { id: 1 } as never;
	const now = (kind: string) => async () => {
		calls.push(kind);
		return refusal ?? stream;
	};
	const within = (kind: string) => async (ms: number, refused: boolean) => {
		calls.push(`${kind} within ${ms} ${refused}`);
		return stream;
	};
	const handle: NativeStreamOpener = {
		createBidiStream: now("bidi"),
		createUniStream: now("uni"),
		openBidiStreamWithin: within("bidi"),
		openUniStreamWithin: within("uni"),
	};
	return { handle, calls, stream };
}

describe("session stream-open options", () => {
	test("invalid wait flags reject before a native open", async () => {
		const { handle, calls } = opener();
		for (const value of [0, "false", null, {}]) {
			await expect(
				openNativeStream(
					handle,
					"bidi",
					{ waitUntilAvailable: value as boolean },
					50,
					watch,
				),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
		}
		expect(calls).toEqual([]);
	});

	test("a refused open waits in the addon only when asked to, and says whose limit it met", async () => {
		const atLimit = nativeFailure("E_LIMIT_EXCEEDED");
		const noCredit = nativeFailure("E_LIMIT_EXCEEDED: no credit", {
			noPeerCredit: true,
		});
		for (const kind of ["bidi", "uni"] as const) {
			const direct = opener(atLimit);
			await expect(
				openNativeStream(direct.handle, kind, undefined, 50, watch),
			).rejects.toBe(atLimit);
			expect(direct.calls).toEqual([kind]);
			for (const [refusal, alreadyRefused] of [
				[atLimit, true],
				[noCredit, false],
			] as const) {
				const { handle, calls, stream } = opener(refusal);
				expect(
					await openNativeStream(
						handle,
						kind,
						{ waitUntilAvailable: true },
						50.9,
						watch,
					),
				).toBe(stream);
				expect(calls).toEqual([kind, `${kind} within 50 ${alreadyRefused}`]);
			}
			const other = nativeFailure("E_SESSION_CLOSED");
			const failed = opener(other);
			await expect(
				openNativeStream(
					failed.handle,
					kind,
					{ waitUntilAvailable: true },
					50,
					watch,
				),
			).rejects.toBe(other);
			expect(failed.calls).toEqual([kind]);
		}
	});

	test("closure during adoption never hands out a dead stream", () => {
		let closed = false;
		const stream = {};
		expect(
			adoptOpenedStream(
				() => stream,
				() => closed,
			),
		).toBe(stream);
		expect(() =>
			adoptOpenedStream(
				() => {
					closed = true;
					return stream;
				},
				() => closed,
			),
		).toThrow("E_SESSION_CLOSED");
	});

	test("native ClientSession and ServerSession take only waitUntilAvailable", async () => {
		const pair = await nativePair();
		try {
			await refusals(pair.client as unknown as Opener, ["waitUntilAvailable"]);
			await refusals(pair.server, ["waitUntilAvailable"]);
		} finally {
			await pair.close();
		}
	});

	test.skipIf(!wasmAvailable)(
		"WasmSession takes none and WasmServerSession only waitUntilAvailable",
		async () => {
			const pair = await wasmPair();
			try {
				await refusals(pair.client as unknown as Opener, []);
				await refusals(pair.server, ["waitUntilAvailable"]);
			} finally {
				await pair.close();
			}
		},
	);
});

describe("W3C facade sendOrder", () => {
	test("converts as WebIDL long long without [EnforceRange]", () => {
		expect(webIdlLongLong(undefined)).toBe(0);
		expect(webIdlLongLong("x")).toBe(0);
		expect(webIdlLongLong(Number.NaN)).toBe(0);
		expect(webIdlLongLong(Number.POSITIVE_INFINITY)).toBe(0);
		expect(webIdlLongLong(1.5)).toBe(1);
		expect(webIdlLongLong(-1.5)).toBe(-1);
		expect(webIdlLongLong("7")).toBe(7);
		expect(webIdlLongLong(2 ** 70)).toBe(0);
		expect(webIdlLongLong(2 ** 63)).toBe(-(2 ** 63));
		expect(webIdlLongLong(2 ** 64 + 2 ** 12)).toBe(2 ** 12);
		expect(() => webIdlLongLong(1n)).toThrow(TypeError);
		expect(() => webIdlLongLong(Symbol("s"))).toThrow(TypeError);
	});

	const values: unknown[] = ["x", 1.5, 2 ** 70, -1, Number.NaN];
	test("native facade opens with any sendOrder a number converts from", async () => {
		const native = await nativePair();
		const wt = new WebTransport(native.client as never);
		try {
			for (const sendOrder of values) {
				expect(
					await outcome(() =>
						wt.createBidirectionalStream({ sendOrder } as never),
					),
				).toBe("opened");
				expect(
					await outcome(() =>
						wt.createUnidirectionalStream({ sendOrder } as never),
					),
				).toBe("opened");
			}
		} finally {
			await native.close();
		}
	});
	test.skipIf(!wasm)(
		"wasm facade opens with any sendOrder a number converts from",
		async () => {
			const pair = await wasmPair();
			try {
				for (const sendOrder of values) {
					expect(
						await outcome(() =>
							pair.facade.createBidirectionalStream({ sendOrder } as never),
						),
					).toBe("opened");
					expect(
						await outcome(() =>
							pair.facade.createUnidirectionalStream({ sendOrder } as never),
						),
					).toBe("opened");
				}
			} finally {
				await pair.close();
			}
		},
	);
});

test("sendOrder applies ToNumber once and propagates conversion errors", () => {
	for (const value of [
		Object(7n),
		{ valueOf: () => 3n },
		{ [Symbol.toPrimitive]: () => 2n },
	]) {
		expect(() => webIdlLongLong(value)).toThrow(TypeError);
	}
	let calls = 0;
	expect(
		webIdlLongLong({
			valueOf() {
				calls++;
				return "-3.8";
			},
		}),
	).toBe(-3);
	expect(calls).toBe(1);
	const sentinel = new Error("conversion");
	let thrown: unknown;
	try {
		webIdlLongLong({
			valueOf() {
				throw sentinel;
			},
		});
	} catch (error) {
		thrown = error;
	}
	expect(thrown).toBe(sentinel);
});

test("SendScheduler preserves the next group and individual rejection on removal", async () => {
	const scheduler = new SendScheduler();
	const started: number[] = [];
	const failure = new Error("job failed");
	const jobs = [1, 1, 2, 3, 3].map((groupId) =>
		scheduler.enqueue({ groupId, sendOrder: 0 }, async () => {
			started.push(groupId);
			if (groupId === 2) throw failure;
		}),
	);
	const results = await withTimeout(
		Promise.allSettled(jobs),
		2000,
		"scheduled jobs",
	);
	expect(started).toEqual([1, 2, 3, 1, 3]);
	expect(results.map((r) => r.status)).toEqual([
		"fulfilled",
		"fulfilled",
		"rejected",
		"fulfilled",
		"fulfilled",
	]);
	const failed = results[2];
	expect(failed?.status === "rejected" && failed.reason).toBe(failure);
});

async function rejectBigInt(
	wt: WebTransport | WasmWebTransport,
	session: Opener,
) {
	const options = { sendOrder: Object(7n) } as never;
	const bidi = spyOn(session, "createBidirectionalStream");
	const uni = spyOn(session, "createUnidirectionalStream");
	try {
		await expect(wt.createBidirectionalStream(options)).rejects.toBeInstanceOf(
			TypeError,
		);
		expect(bidi).not.toHaveBeenCalled();
		await expect(wt.createUnidirectionalStream(options)).rejects.toBeInstanceOf(
			TypeError,
		);
		expect(uni).not.toHaveBeenCalled();
		expect(() => wt.datagrams.createWritable(options)).toThrow(TypeError);
	} finally {
		bidi.mockRestore();
		uni.mockRestore();
	}
}
test("native sendOrder rejects boxed BigInt before allocating", async () => {
	const pair = await nativePair();
	try {
		await rejectBigInt(
			new WebTransport(pair.client as never),
			pair.client as Opener,
		);
	} finally {
		await pair.close();
	}
});
test.skipIf(!wasm)(
	"wasm sendOrder rejects boxed BigInt before allocating",
	async () => {
		const pair = await wasmPair();
		try {
			await rejectBigInt(pair.facade, pair.client as Opener);
		} finally {
			await pair.close();
		}
	},
);

test("SendScheduler leaves the next priority batch to its own microtask", async () => {
	const scheduler = new SendScheduler();
	const started: string[] = [];
	const jobs: Promise<void>[] = [];
	function submit(label: string, sendOrder = 0) {
		jobs.push(
			scheduler.enqueue({ groupId: 1, sendOrder }, async () => {
				started.push(label);
			}),
		);
	}
	submit("first");
	queueMicrotask(() => {
		// The priority submission is already scheduled when the next batch begins.
		// A redundant drain from the first batch could run before that submission.
		queueMicrotask(() => submit("high", 10));
		submit("low");
	});
	submit("second");
	await Promise.resolve();
	await Promise.resolve();
	expect(jobs).toHaveLength(4);
	await withTimeout(Promise.all(jobs), 2000, "priority batches");
	expect(started).toEqual(["first", "second", "high", "low"]);
});
