import { expect, test } from "bun:test";
import { WasmClientLog } from "../../../src/wasm/client/client-log.js";
import { validateWasmConnectOptions } from "../../../src/wasm/client/connect-options.js";
import type { WasmTransportManager } from "../../../src/wasm/manager/manager.js";
import {
	ManagerMetrics,
	type ManagerMetricsHost,
} from "../../../src/wasm/manager/manager-metrics.js";
import { writeAllToWasmStream } from "../../../src/wasm/session/stream-write.js";

test("trust option diagnostics name the omitted trust mechanism and reject mixed pin sources", () => {
	const serverCertificateHashes = [
		{ algorithm: "sha-256" as const, value: new Uint8Array(32) },
	];
	expect(() => validateWasmConnectOptions({ caPem: " " })).toThrow(
		/caPem .*omit it to pass no CA/,
	);
	expect(() => validateWasmConnectOptions({ certHashBase64: " " })).toThrow(
		/certHashBase64 .*omit it to pass no pin/,
	);
	expect(() =>
		validateWasmConnectOptions({ serverCertificateHashes }),
	).not.toThrow();
	for (const key of ["caPem", "certHashBase64"]) {
		expect(() =>
			validateWasmConnectOptions({
				serverCertificateHashes,
				[key]: "valid text",
			}),
		).toThrow(
			new RegExp(`serverCertificateHashes and ${key} are mutually exclusive`),
		);
	}
});

test("uni and bidi limits each latch their own warning", () => {
	const messages: string[] = [];
	const log = new WasmClientLog(
		(e) => messages.push(e.msg),
		false,
		"example.test:443",
	);
	for (const bidi of [false, false, true, true]) log.streamLimit(bidi);
	expect(messages).toEqual([
		"limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)",
		"limit exceeded: maxStreamsPerSessionBidi (E_LIMIT_EXCEEDED)",
	]);
});

test("a partial write snapshots its outstanding bytes across repeated waits and counts one wait", async () => {
	const source = Buffer.from([99, 1, 2, 3, 99]).subarray(1, 4);
	const metrics = new ManagerMetrics({} as ManagerMetricsHost);
	const session = {};
	const mgr = {
		metrics,
		options: { limits: { backpressureTimeoutMs: 1000 } },
		endpoint: {
			waitForProgress: async () => {
				source.fill(42);
			},
		},
	} as unknown as WasmTransportManager;
	const chunks: number[][] = [];
	await writeAllToWasmStream(
		mgr,
		1,
		source,
		(data) => {
			chunks.push([...data]);
			return chunks.length === 1 ? 1 : chunks.length === 2 ? 0 : data.length;
		},
		() => null,
		() => false,
		session as Parameters<typeof writeAllToWasmStream>[6],
	);
	expect(chunks).toEqual([
		[1, 2, 3],
		[2, 3],
		[2, 3],
	]);
	expect(metrics.streamWritesOf(session)).toEqual({
		streamWriteWaitCount: 1,
		streamWriteTimeoutCount: 0,
	});
});
