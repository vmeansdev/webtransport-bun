import { expect, jest, test } from "bun:test";
import {
	copyFileSync,
	mkdirSync,
	mkdtempSync,
	rmSync,
	symlinkSync,
	unlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { fileURLToPath } from "node:url";
import { connectWithNative } from "../../src/native/client/client-connect.js";
import { ReadGroupPump } from "../../src/native/recv/read-group-pump.js";
import { metricsToPrometheus } from "../../src/native/server/prometheus.js";
import { SessionStreams } from "../../src/native/streams/session-streams.js";
import {
	WT_ENDED_WITH_SESSION,
	WT_SESSION_END,
} from "../../src/native/streams/stream-common.js";
import { WeakRefSet } from "../../src/native/streams/weak-ref-set.js";
import { WasmClientLog } from "../../src/wasm/client/client-log.js";
import { DatagramWaiters } from "../../src/wasm/manager/manager-datagram-waiters.js";
import { normalizeWasmEndpointOptions } from "../../src/wasm/options.js";
import {
	generateCert,
	WasmCertRotator,
} from "../../src/wasm/server/wasm-cert.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";

test("missing and non-Error wasm artifacts preserve loader diagnostics and cause", async () => {
	const root = mkdtempSync(join(tmpdir(), "wt-load-error-"));
	const links: string[] = [];
	const source = fileURLToPath(new URL("../../src", import.meta.url));
	try {
		for (const kind of ["missing", "primitive"]) {
			const dir = join(root, kind);
			// Keep the real entrypoint isolated so its relative wasm-dist import
			// resolves inside this fixture. Share only its static dependencies.
			const src = join(dir, "src");
			mkdirSync(src, { recursive: true });
			copyFileSync(join(source, "wasm.ts"), join(src, "wasm.ts"));
			for (const name of ["shared", "wasm"]) {
				const link = join(src, name);
				symlinkSync(
					join(source, name),
					link,
					process.platform === "win32" ? "junction" : "dir",
				);
				links.push(link);
			}
			if (kind === "primitive") {
				const glue = join(dir, "wasm-dist", "node");
				mkdirSync(glue, { recursive: true });
				writeFileSync(
					join(glue, "webtransport_wasm.js"),
					'throw "broken glue"',
				);
			}
			const { loadWasmModule } = await import(join(dir, "src", "wasm.ts"));
			const failure = await loadWasmModule().catch((cause: unknown) => cause);
			expect(failure).toBeInstanceOf(Error);
			if (kind === "primitive") expect(failure.cause).toBe("broken glue");
			else expect(failure.cause.message).toContain("webtransport_wasm.js");
			const reason =
				kind === "primitive" ? "broken glue" : failure.cause.message;
			expect(failure.message).toBe(
				`prebuilt wasm module could not be loaded (${reason}): run \`bun run build:wasm:dist\` in a source checkout, or reinstall the published package`,
			);
		}
	} finally {
		for (const link of links) unlinkSync(link);
		rmSync(root, { recursive: true, force: true });
	}
});

test("a stale unstarted registration is pruned before its finalizer runs", () => {
	const pump = new ReadGroupPump({} as never);
	const add = WeakRefSet.prototype.add;
	let probes = 0;
	try {
		WeakRefSet.prototype.add = function (target) {
			const ref = add.call(this, target);
			Object.defineProperty(ref, "deref", {
				value: () => {
					probes++;
					return undefined;
				},
			});
			return ref;
		};
		pump.attach({ feedReadGroup: async () => null } as never, {} as never);
	} finally {
		WeakRefSet.prototype.add = add;
	}
	expect(pump.size).toBe(0);
	expect(pump.size).toBe(0);
	expect(probes).toBe(1);
});

test("owner lost before first pull closes the stream without starting a feeder", async () => {
	const pump = new ReadGroupPump({} as never);
	let starts = 0;
	const stream = pump.attach(
		{
			feedReadGroup: async () => {
				starts++;
				return null;
			},
		} as never,
		{ current: () => null } as never,
	);
	expect(pump.size).toBe(1);
	expect(
		(await readWithTimeout(stream.getReader(), 1000, "released owner")).done,
	).toBe(true);
	expect(starts).toBe(0);
	expect(pump.size).toBe(0);
});

test("a settled owner throwing on failure cannot poison the group", async () => {
	const failure = new Error("prepare failed");
	const pump = new ReadGroupPump({
		prepare() {
			throw failure;
		},
		wake() {},
	} as never);
	const handle = { feedReadGroup: async () => null };
	const reported: unknown[] = [];
	const first = pump.attach(
		handle as never,
		{
			current: () => handle,
			onCancel() {},
			onError(error: unknown) {
				reported.push(error);
				throw new Error("already settled");
			},
		} as never,
	);
	const reader = first.getReader();
	const pending = readWithTimeout(reader, 1000, "cancel detached reader");
	await Promise.resolve();
	await withTimeout(reader.cancel(), 1000, "cancel");
	expect((await pending).done).toBe(true);
	expect(reported).toEqual([failure]);
	expect(pump.size).toBe(0);
	const second = pump.attach(
		handle as never,
		{ current: () => handle, onError: (error: unknown) => error } as never,
	);
	await expect(
		readWithTimeout(second.getReader(), 1000, "independent failure"),
	).rejects.toBe(failure);
});

test("retry failure rejects only the failed send and restores the entire session budget", async () => {
	const queue = new DatagramWaiters({
		options: normalizeWasmEndpointOptions({
			limits: {
				maxQueuedBytesPerSession: 2,
				maxQueuedBytesPerStream: 2,
				backpressureTimeoutMs: 1000,
			},
		}),
		recordBackpressureWait() {},
		recordBackpressureTimeout() {},
	});
	const failure = new Error("transport refused");
	const attempts: number[] = [];
	const sender = {
		_trySendDatagram(bytes: Uint8Array) {
			attempts.push(bytes[0] ?? -1);
			if (bytes[0] === 1) throw failure;
			return true;
		},
	};
	const results = Promise.allSettled([
		queue.await(sender, Uint8Array.of(1)),
		queue.await(sender, Uint8Array.of(2)),
	]);
	queue.wake();
	const [bad, good] = await withTimeout(results, 200, "single wake");
	expect(bad.status).toBe("rejected");
	if (bad.status === "rejected") expect(bad.reason).toBe(failure);
	expect(good).toEqual({ status: "fulfilled", value: undefined });
	expect(queue.has(sender)).toBe(false);
	const full = queue.await(sender, Uint8Array.of(3, 4));
	queue.wake();
	await withTimeout(full, 200, "reclaimed credit");
	expect(attempts).toEqual([1, 2, 3]);
});

for (const code of ["E_LIMIT_EXCEEDED", "E_RATE_LIMITED"]) {
	test(`refusal logs ${code} once without close detail`, () => {
		const logs: unknown[] = [];
		const logger = new WasmClientLog((e) => logs.push(e), false, "private");
		logger.sessionEnded(`${code}: private`);
		logger.sessionEnded(code);
		expect(logs).toEqual([
			{ level: "warn", msg: `session refused by the server: ${code}` },
		]);
	});
}

test("certificate generation requires callable wasm glue", () => {
	expect(() => generateCert({} as never)).toThrow(
		"E_INVALID_ARGUMENT: wasm must supply wt_generate_cert",
	);
});

test("failed rotation reporter preserves original failure and schedules retry", () => {
	jest.useFakeTimers();
	jest.setSystemTime(new Date("2026-03-01T00:00:00Z"));
	const original = console.error;
	const seen: unknown[][] = [];
	const cause = new Error("distribution");
	let attempts = 0;
	let rotator: WasmCertRotator | undefined;
	try {
		console.error = (...args) => {
			seen.push(args);
		};
		rotator = new WasmCertRotator(
			{
				wt_generate_cert: () =>
					JSON.stringify({
						certPem: "c",
						keyPem: "k",
						certDerBase64: "d",
						hashBase64: "h",
					}),
			},
			"localhost",
			14,
			() => {
				if (++attempts === 1) throw cause;
			},
			() => {
				throw new Error("reporter");
			},
		);
		jest.advanceTimersByTime(12 * 86400000 - 3600000);
		expect(seen).toHaveLength(1);
		expect(seen[0]?.[1]).toBe(cause);
		jest.advanceTimersByTime(59_999);
		expect(attempts).toBe(1);
		jest.advanceTimersByTime(1);
		expect(attempts).toBe(2);
	} finally {
		rotator?.stop();
		console.error = original;
		jest.useRealTimers();
	}
});

test("a legacy histogram without cumulative samples keeps its total and supplies zero for unknown buckets", () => {
	const samples = metricsToPrometheus({
		handshake_latency: { le: [0.5], count: 3, sum_secs: 4 },
	} as never)
		.split("\n")
		.filter((line) =>
			line.startsWith("webtransport_handshake_latency_seconds_"),
		);
	expect(samples).toEqual([
		'webtransport_handshake_latency_seconds_bucket{le="0.5"} 0',
		'webtransport_handshake_latency_seconds_bucket{le="+Inf"} 3',
		"webtransport_handshake_latency_seconds_count 3",
		"webtransport_handshake_latency_seconds_sum 4",
	]);
});

test("a disposal failure cannot suppress subsequent handles at a session's end", () => {
	const disposed: number[] = [];
	const streams = new SessionStreams();
	const handles = [1, 2].map((id) => ({
		dispose() {
			disposed.push(id);
			if (id === 1) throw Error("released");
		},
	}));
	for (const handle of handles)
		streams.track(
			Object.assign(new PassThrough(), {
				[WT_SESSION_END]() {},
				[WT_ENDED_WITH_SESSION]: () => true,
			}),
			handle,
		);
	streams.end();
	expect(disposed).toEqual([1, 2]);
});

test("strict and ordinary native handshake timeout names preserve the same code", async () => {
	for (const strict of [true, false]) {
		const pending = connectWithNative(
			{
				connect: (
					_url: string,
					_opts: string,
					_closed: unknown,
					cb: (err: Error) => void,
				) => cb(nativeFailure("E_HANDSHAKE_TIMEOUT: connect timed out")),
			} as never,
			"https://127.0.0.1:1",
			"{}",
			strict,
		);
		await expect(
			withTimeout(pending, 1000, "handshake deadline"),
		).rejects.toMatchObject({
			code: "E_HANDSHAKE_TIMEOUT",
			name: strict ? "TimeoutError" : "WebTransportError",
		});
	}
});
