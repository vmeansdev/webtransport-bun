import { expect, test } from "bun:test";
import { DATAGRAM_MIRROR_MAX } from "../../src/native/datagrams/datagram-mirror-core.js";
import { MIRROR_REPORTS_RING_CAP } from "../../src/native/datagrams/datagram-mirror-paced.js";
import { egressPacerOptionsError } from "../../src/native/options/validate-limits.js";
import * as errors from "../../src/shared/errors.js";
import { validateCloseInfo } from "../../src/shared/options/close-info.js";
import {
	LIMIT_CEILINGS,
	LIMIT_FLOORS,
	limitRangeError,
} from "../../src/shared/options/limit-ranges.js";
import { isPlainOptionsObject } from "../../src/shared/options/plain-object.js";
import { validateServerCertificateHashEntries } from "../../src/shared/options/server-certificate-hashes.js";
import { decodePem } from "../../src/shared/options/server-tls-args.js";
import { normalizeW3CBrowserName } from "../../src/shared/options/w3c-client-options.js";
import {
	IdleStreamWarning,
	StreamActivity,
} from "../../src/shared/stream-idle.js";
import {
	DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES,
	DIRECT_SOCKETS_MAX_PENDING_WRITES,
} from "../../src/wasm/transport/direct-sockets.js";

test("stable error names and independent resource ceilings", () => {
	expect(errors).toMatchObject({
		E_TLS: "E_TLS",
		E_HANDSHAKE_TIMEOUT: "E_HANDSHAKE_TIMEOUT",
		E_SESSION_CLOSED: "E_SESSION_CLOSED",
		E_SESSION_IDLE_TIMEOUT: "E_SESSION_IDLE_TIMEOUT",
		E_SERVER_CLOSING: "E_SERVER_CLOSING",
		E_STREAM_RESET: "E_STREAM_RESET",
		E_STOP_SENDING: "E_STOP_SENDING",
		E_QUEUE_FULL: "E_QUEUE_FULL",
		E_BACKPRESSURE_TIMEOUT: "E_BACKPRESSURE_TIMEOUT",
		E_LIMIT_EXCEEDED: "E_LIMIT_EXCEEDED",
		E_RATE_LIMITED: "E_RATE_LIMITED",
		E_INVALID_ARGUMENT: "E_INVALID_ARGUMENT",
		E_UNSUPPORTED_ARGUMENT: "E_UNSUPPORTED_ARGUMENT",
		E_INTERNAL: "E_INTERNAL",
	});
	expect(DATAGRAM_MIRROR_MAX).toBe(10000);
	expect(MIRROR_REPORTS_RING_CAP).toBe(4096);
	expect(DIRECT_SOCKETS_MAX_PENDING_WRITES).toBe(256);
	expect(DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES).toBe(4194304);
});

// SPEC.md, Accepted limit ranges. These are individual field checks before
// cross-field budgets and engine-specific restrictions.
const floors = {
	maxSessions: 1,
	maxHandshakesInFlight: 1,
	maxStreamsPerSessionBidi: 0,
	maxStreamsPerSessionUni: 0,
	maxStreamsGlobal: 0,
	maxDatagramSize: 1,
	maxQueuedBytesGlobal: 0,
	maxQueuedBytesPerSession: 0,
	maxQueuedBytesPerStream: 1,
	backpressureTimeoutMs: 100,
	handshakeTimeoutMs: 100,
	idleTimeoutMs: 1000,
	keepAliveIntervalMs: 0,
	streamIdleWarningMs: 0,
};
const ceilings: Record<string, number> = {
	maxStreamsPerSessionBidi: 65536,
	maxStreamsPerSessionUni: 65536,
	backpressureTimeoutMs: 2147483647,
	handshakeTimeoutMs: 2147483647,
	idleTimeoutMs: 2147483647,
	keepAliveIntervalMs: 2147483647,
	streamIdleWarningMs: 2147483647,
};
test("limit range tables cover the specified integer fields", () => {
	expect(LIMIT_FLOORS).toEqual(floors);
	expect(LIMIT_CEILINGS).toEqual(ceilings);
});
for (const [key, min] of Object.entries(floors)) {
	test(`limit range for ${key} includes both endpoints`, () => {
		const max = ceilings[key] ?? Number.MAX_SAFE_INTEGER;
		for (const v of [undefined, min, max])
			expect(limitRangeError(key, v)).toBeNull();
		for (const v of [min - 1, min + 0.5, max + 1, 2 ** 53])
			expect(limitRangeError(key, v)).toContain(`limits.${key} must be`);
		for (const v of [NaN, Infinity, -Infinity, null, "1"])
			expect(limitRangeError(key, v)).toContain(
				`limits.${key} must be a finite number`,
			);
	});
}
test("plain dictionaries and pacer integer ranges", () => {
	const record = Object.assign(Object.create(null), { pps: 1 });
	expect(isPlainOptionsObject(record)).toBe(true);
	expect(isPlainOptionsObject(null)).toBe(false);
	expect(isPlainOptionsObject(new Map())).toBe(false);
	expect(egressPacerOptionsError(record)).toBeNull();
	expect(egressPacerOptionsError({})).toContain("egressPacer.pps");
	for (const [key, max] of Object.entries({
		pps: 1000000,
		clump: 64,
		queueMs: 5000,
	})) {
		for (const value of [1, max])
			expect(egressPacerOptionsError({ pps: 1, [key]: value })).toBeNull();
		for (const value of [0, 1.5, max + 1, NaN, "1"])
			expect(egressPacerOptionsError({ pps: 1, [key]: value })).toContain(
				`egressPacer.${key} must be an integer 1..${max}`,
			);
	}
});
test("close dictionary permits empty facade info and enforces UTF8 bytes", () => {
	expect(() => validateCloseInfo(null, false, "closeCode")).not.toThrow();
	expect(() =>
		validateCloseInfo({ reason: `${"€".repeat(341)}a` }),
	).not.toThrow();
	expect(
		() => validateCloseInfo({ reason: "€".repeat(341) + "ab" }),
		"reject exactly 1025 UTF-8 bytes",
	).toThrow(expect.objectContaining({ code: "E_INVALID_ARGUMENT" }));
	expect(() => validateCloseInfo({ reason: "€".repeat(342) })).toThrow(
		/E_INVALID_ARGUMENT/,
	);
});
test("idle threshold includes equality and requires every owner to leave", async () => {
	const a = new StreamActivity();
	expect(a.idle(100, 10)).toBe(false);
	a.at = 10;
	expect(a.idle(19, 10)).toBe(false);
	expect(a.idle(20, 10)).toBe(true);
	const only = new StreamActivity();
	only.at = 10;
	const attached = only.attachSink({ async close() {} });
	expect(only.idle(only.at + 100, 10), "sink alone prevents idle").toBe(false);
	await attached.close();
	expect(only.idle(only.at + 100, 10)).toBe(true);
	a.engage();
	const sink = a.attachSink({ async close() {} });
	await sink.close();
	await sink.close();
	expect(a.idle(a.at + 100, 10)).toBe(false);
	a.disengage();
	expect(a.idle(a.at + 100, 10)).toBe(true);
	a.disengage();
	expect(a.idle(a.at + 100, 10)).toBe(true);
	const unexpected = (): never => {
		throw new Error("disabled warning ran");
	};
	const warning = new IdleStreamWarning(0, unexpected, unexpected);
	expect(warning.armed).toBe(false);
	warning.capReached();
});

test("pinning requires a BufferSource with exactly 32 visible bytes", () => {
	const check = (value: unknown) =>
		validateServerCertificateHashEntries([{ algorithm: "sha-256", value }]);
	for (const value of [
		null,
		{ byteLength: 32 },
		"a".repeat(32),
		new Uint8Array(31),
		new Uint8Array(33),
	]) {
		expect(() => check(value)).toThrow(/E_INVALID_ARGUMENT/);
	}
	expect(() => check(new DataView(new ArrayBuffer(40), 4, 32))).not.toThrow();
	expect(() => check(new ArrayBuffer(32))).not.toThrow();
});
test("PEM decoding preserves the selected byte view without trimming", () => {
	const pem = "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";
	expect(decodePem(new TextEncoder().encode(`x${pem}y`).subarray(1, -1))).toBe(
		pem,
	);
});
test("strict browser names follow the SPEC mapping and exclude non-facade reasons", () => {
	const names = {
		E_TLS: "NetworkError",
		E_HANDSHAKE_TIMEOUT: "TimeoutError",
		E_BACKPRESSURE_TIMEOUT: "TimeoutError",
		E_SESSION_CLOSED: "InvalidStateError",
		E_SESSION_IDLE_TIMEOUT: "InvalidStateError",
		E_STREAM_RESET: "AbortError",
		E_STOP_SENDING: "AbortError",
		E_LIMIT_EXCEEDED: "QuotaExceededError",
		E_QUEUE_FULL: "QuotaExceededError",
		E_RATE_LIMITED: "QuotaExceededError",
		E_INVALID_ARGUMENT: "TypeError",
		E_UNSUPPORTED_ARGUMENT: "NotSupportedError",
		E_INTERNAL: "OperationError",
		E_SERVER_CLOSING: undefined,
		E_SINK_ACTIVE: undefined,
		E_SINK_ALREADY_OPEN: undefined,
		E_SINK_BAD_BUFFER: undefined,
		E_SINK_BAD_OPTIONS: undefined,
		E_SINK_CLOSED: undefined,
		E_SINK_FRAME_FAULT: undefined,
		E_SINK_INTERNAL: undefined,
		E_SINK_LIMIT: undefined,
		E_SINK_OVERSIZED: undefined,
		E_SINK_READ_ACTIVE: undefined,
		E_SINK_STALLED: undefined,
	} satisfies Record<
		Parameters<typeof normalizeW3CBrowserName>[0],
		string | undefined
	>;
	for (const code of Object.keys(names) as (keyof typeof names)[])
		expect(normalizeW3CBrowserName(code)).toBe(names[code]);
});
