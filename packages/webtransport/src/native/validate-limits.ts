import { E_INVALID_ARGUMENT } from "../errors.js";
import { isPlainOptionsObject } from "../options.js";
import type { ServerInternals } from "../server-internals.js";
import type { ErrorCode } from "../types.js";
import { createW3CMappedError as createMappedError } from "../w3c-client-options.js";
import { DEFAULT_RATE_LIMITS } from "./types-limits.js";

/** Registered maxima, mirrored from egress_pacer.rs (`PPS_MAX`, `QUEUE_MS_MAX`). */
const EGRESS_PACER_PPS_MAX = 1_000_000;
const EGRESS_PACER_QUEUE_MS_MAX = 5_000;

/** Why an `egressPacer` option is malformed, or `null` when it is not. */
/** @internal */
export function egressPacerOptionsError(value: unknown): string | null {
	if (!isPlainOptionsObject(value)) return "egressPacer must be an object";
	const { pps, clump, queueMs } = value as Record<string, unknown>;
	if (
		typeof pps !== "number" ||
		!Number.isInteger(pps) ||
		pps < 1 ||
		pps > EGRESS_PACER_PPS_MAX
	)
		return `egressPacer.pps must be an integer 1..${EGRESS_PACER_PPS_MAX}`;
	if (
		clump !== undefined &&
		(typeof clump !== "number" ||
			!Number.isInteger(clump) ||
			clump < 1 ||
			clump > 64)
	)
		return "egressPacer.clump must be an integer 1..64";
	if (
		queueMs !== undefined &&
		(typeof queueMs !== "number" ||
			!Number.isInteger(queueMs) ||
			queueMs < 1 ||
			queueMs > EGRESS_PACER_QUEUE_MS_MAX)
	)
		return `egressPacer.queueMs must be an integer 1..${EGRESS_PACER_QUEUE_MS_MAX}`;
	return null;
}

/**
 * Forward the pacer's diagnostic accessors, or forward nothing.
 *
 * The facade closes over the native handle, so without these the pacer's own
 * counters are unreachable from bench code. Pure accessors — they cannot
 * influence pacing or any measured path.
 *
 * The absence is the point. A current addon answers `"{}"` when the pacer knob
 * is off, so a forward that substituted `"{}"` for a method the addon does not
 * have would make a stale addon read as a deliberate unpaced run: a paced bench
 * cell would then produce an artifact with no pacer stats and nothing saying
 * why. Callers that need the pacer must check `typeof
 * __TESTING__.serverInternals(server).__pacerStatsJson === "function"` and
 * refuse when it is not.
 */
/** @internal */
export function pacerStatsForwards(handle: {
	__pacerStatsSnapshot?(): number;
	__pacerStatsJson?(token?: number): string;
}): Pick<ServerInternals, "__pacerStatsSnapshot" | "__pacerStatsJson"> {
	const snapshot = handle.__pacerStatsSnapshot;
	const json = handle.__pacerStatsJson;
	return {
		...(typeof snapshot === "function"
			? { __pacerStatsSnapshot: () => snapshot.call(handle) }
			: {}),
		...(typeof json === "function"
			? { __pacerStatsJson: (token?: number) => json.call(handle, token) }
			: {}),
	};
}

/**
 * Create an in-process WebTransport server.
 *
 * @param opts - Server configuration. Requires `port`, `tls` (certPem, keyPem), and `onSession` callback.
 * A `certPem` without a `keyPem` (or the reverse) is `E_INVALID_ARGUMENT`; the SNI map holds at most 1024 entries (`E_LIMIT_EXCEEDED`).
 * @returns WebTransportServer with address, live TLS management methods, `close()`, and `metricsSnapshot()`.
 * @throws Error if native addon is not loaded.
 * @throws WebTransportError with a stable `code` for every other failure:
 *   `E_INVALID_ARGUMENT` (malformed options, including a missing or
 *   out-of-range `port`, an invalid or duplicate SNI `serverName`, a bad
 *   `unknownSniPolicy`, SNI management without an explicit default
 *   certificate), `E_UNSUPPORTED_ARGUMENT` (e.g. server `tls.caPem`), `E_TLS`
 *   (the certificate/key material itself is missing, unparseable or
 *   mismatched) or `E_INTERNAL` (the server could not start, e.g. the port is
 *   in use). The TLS methods reject the same way.
 *
 * @example
 * ```ts
 * const server = createServer({
 *   port: 4433,
 *   tls: { certPem: "...", keyPem: "..." },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * // server.address.port
 * await server.close();
 * ```

/** `tls.unknownSniPolicy`: absent means default unless the caller requires it. */
/** @internal */
export function validateUnknownSniPolicy(
	policy: unknown,
	required = false,
): void {
	if (policy === undefined && !required) return;
	if (policy !== "reject" && policy !== "default") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: unknownSniPolicy must be "reject" or "default", got ${JSON.stringify(policy) ?? String(policy)}`,
		);
	}
}

/** @internal */
export const VALID_CONGESTION = new Set([
	"default",
	"throughput",
	"low-latency",
]);
/** Hard cap on advertised QPACK dynamic-table capacity (mirrors the native `MAX_QPACK_TABLE_CAPACITY`, 64 KiB). */
const MAX_QPACK_TABLE_CAPACITY = 65536;

/**
 * Both QPACK options, validated the same way on the server and the client.
 * A capacity above the cap is rejected rather than clamped: silently
 * advertising something other than what was asked for would be a worse answer
 * than saying no.
 */
/**
 * The smallest accepted value of every integer `limits` field (the QUIC
 * windows are checked separately). Anything lower, negative or fractional is
 * rejected rather than clamped, so the value in force is the value asked for.
 * Mirrored by the native parser (`crates/native/src/limits.rs`).
 */
const LIMIT_FLOORS: Readonly<Record<string, number>> = Object.freeze({
	maxSessions: 1,
	maxHandshakesInFlight: 1,
	maxStreamsPerSessionBidi: 0,
	maxStreamsPerSessionUni: 0,
	maxStreamsGlobal: 0,
	maxDatagramSize: 1,
	maxQueuedBytesGlobal: 0,
	maxQueuedBytesPerSession: 0,
	maxQueuedBytesPerStream: 0,
	backpressureTimeoutMs: 100,
	handshakeTimeoutMs: 100,
	idleTimeoutMs: 1000,
	keepAliveIntervalMs: 0,
});

/**
 * Largest accepted value of a bounded `limits` field. Stream caps: quinn
 * allocates per permitted remote stream when a connection is created, so an
 * unbounded cap costs O(limit) time and memory per connection. Millisecond
 * options: JS timers take a signed 32-bit delay and fire after 1 ms above it.
 * Mirrored by the native parser (`crates/native/src/limits.rs`).
 */
const MAX_STREAMS_PER_SESSION = 65_536;
const MAX_TIMER_MS = 2_147_483_647;
const LIMIT_CEILINGS: Readonly<Record<string, number>> = Object.freeze({
	maxStreamsPerSessionBidi: MAX_STREAMS_PER_SESSION,
	maxStreamsPerSessionUni: MAX_STREAMS_PER_SESSION,
	backpressureTimeoutMs: MAX_TIMER_MS,
	handshakeTimeoutMs: MAX_TIMER_MS,
	idleTimeoutMs: MAX_TIMER_MS,
	keepAliveIntervalMs: MAX_TIMER_MS,
});

/** Every numeric `limits` field native reads (the windows are checked below). */
const NUMERIC_LIMIT_KEYS = Object.keys(LIMIT_FLOORS);

/**
 * Reject a malformed `limits` object instead of letting native silently fall
 * back to defaults: native reads `null`, a non-number or (for the explicit
 * QUIC windows) anything but a positive integer as "unset". Only an absent
 * field means default; `limits: null` itself is rejected too.
 */
/** @internal */
export function validateLimitsShape(
	limits: unknown,
	strictW3CErrors?: boolean,
	field = "limits",
): void {
	if (limits === undefined) return;
	const fail = (msg: string): never => {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${msg}`,
			strictW3CErrors,
		);
	};
	if (!isPlainOptionsObject(limits)) fail(`${field} must be an object`);
	const record = limits as Record<string, unknown>;
	const numericKeys =
		field === "limits" ? NUMERIC_LIMIT_KEYS : NUMERIC_RATE_LIMIT_KEYS;
	for (const key of numericKeys) {
		const value = record[key];
		if (value === undefined) continue;
		if (typeof value !== "number" || !Number.isFinite(value))
			fail(`${field}.${key} must be a finite number, got ${String(value)}`);
		const n = value as number;
		if (field === "limits") {
			const floor = LIMIT_FLOORS[key] ?? 0;
			if (!Number.isSafeInteger(n) || n < floor)
				fail(`${field}.${key} must be an integer >= ${floor}, got ${n}`);
			const ceiling = LIMIT_CEILINGS[key];
			if (ceiling !== undefined && n > ceiling)
				fail(`${field}.${key} must be <= ${ceiling}, got ${n}`);
		} else if (key.endsWith("PerSec")) {
			if (n < 0) fail(`${field}.${key} must be >= 0, got ${n}`);
		} else if (!Number.isSafeInteger(n) || n < 0) {
			fail(`${field}.${key} must be an integer >= 0, got ${n}`);
		}
	}
	if (field === "limits") validateQuicWindows(record, strictW3CErrors);
}

/**
 * Every numeric `rateLimits` field native reads: `*PerSec` rates are
 * non-negative numbers (fractional rates are fine), bursts are non-negative
 * token counts.
 */
const NUMERIC_RATE_LIMIT_KEYS = Object.keys(DEFAULT_RATE_LIMITS);

/**
 * Reject a malformed explicit QUIC window instead of letting native silently
 * fall back to the governor-derived one (it reads anything but a positive
 * integer as "unset"). Omitted stays omitted; set means a positive safe
 * integer.
 */
/** @internal */
export function validateQuicWindows(
	limits: Record<string, unknown>,
	strictW3CErrors?: boolean,
): void {
	for (const key of [
		"streamReceiveWindow",
		"receiveWindow",
		"sendWindow",
	] as const) {
		const value = (limits as Record<string, unknown>)[key];
		if (value === undefined) continue;
		if (
			typeof value !== "number" ||
			!Number.isSafeInteger(value) ||
			value < 1
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: limits.${key} must be a positive integer (bytes), got ${String(value)}`,
				strictW3CErrors,
			);
		}
	}
}

/** @internal */
export function validateQpackOptions(
	opts: {
		qpackMaxTableCapacity?: number;
		enableDynamicQpack?: boolean;
	},
	strictW3CErrors?: boolean,
): void {
	if (
		opts.enableDynamicQpack !== undefined &&
		typeof opts.enableDynamicQpack !== "boolean"
	) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: enableDynamicQpack must be a boolean",
			strictW3CErrors,
		);
	}
	const cap = opts.qpackMaxTableCapacity;
	if (
		cap !== undefined &&
		(!Number.isInteger(cap) || cap < 0 || cap > MAX_QPACK_TABLE_CAPACITY)
	) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: qpackMaxTableCapacity must be an integer between 0 and ${MAX_QPACK_TABLE_CAPACITY}, got ${cap}`,
			strictW3CErrors,
		);
	}
}
