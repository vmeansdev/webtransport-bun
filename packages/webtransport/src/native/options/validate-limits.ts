import { E_INVALID_ARGUMENT } from "../../shared/errors.js";
import {
	LIMIT_FLOORS,
	limitRangeError,
} from "../../shared/options/limit-ranges.js";
import {
	isPlainOptionsObject,
	unknownOptionError,
} from "../../shared/options/options.js";
import type { ErrorCode } from "../../shared/types.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import { EGRESS_PACER_OPTION_KEYS } from "./option-keys.js";
import { DEFAULT_RATE_LIMITS } from "../types/types-limits.js";

/** Registered maxima, mirrored from egress_pacer.rs (`PPS_MAX`, `QUEUE_MS_MAX`). */
const EGRESS_PACER_PPS_MAX = 1_000_000;
const EGRESS_PACER_QUEUE_MS_MAX = 5_000;

/**
 * Why an `egressPacer` option is malformed, or `null` when it is not.
 * @internal
 */
export function egressPacerOptionsError(value: unknown): string | null {
	if (!isPlainOptionsObject(value)) return "egressPacer must be an object";
	const unknownKey = unknownOptionError(
		value,
		EGRESS_PACER_OPTION_KEYS,
		"egressPacer",
	);
	if (unknownKey !== null) return unknownKey;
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

/** @internal */
export const VALID_CONGESTION = new Set([
	"default",
	"throughput",
	"low-latency",
]);
/** Hard cap on advertised QPACK dynamic-table capacity (mirrors the native `MAX_QPACK_TABLE_CAPACITY`, 64 KiB). */
const MAX_QPACK_TABLE_CAPACITY = 65536;

/** Every numeric `limits` field native reads (the windows are checked below). */
const NUMERIC_LIMIT_KEYS = Object.keys(LIMIT_FLOORS);

/**
 * Reject a malformed `limits` object instead of letting native silently fall
 * back to defaults: native reads `null`, a non-number or (for the explicit
 * QUIC windows) anything but a positive integer as "unset". Only an absent
 * field means default; `limits: null` itself is rejected too.
 * @internal
 */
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
			const error = limitRangeError(key, n, field);
			if (error !== null) fail(error);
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
 * @internal
 */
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

/**
 * The QPACK capacity, validated the same way on the server and the client.
 * A capacity above the cap is rejected rather than clamped: silently
 * advertising something other than what was asked for would be a worse answer
 * than saying no.
 *
 * @internal
 */
export function validateQpackOptions(
	opts: { qpackMaxTableCapacity?: number },
	strictW3CErrors?: boolean,
): void {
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
