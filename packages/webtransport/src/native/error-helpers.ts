import { normalizeCloseInfo } from "../shared/options/close-info.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../shared/errors.js";
import type {
	CloseInfo,
	ErrorCode,
	WebTransportCloseInfo,
} from "../shared/types.js";
import type { NativeFailure } from "./native-failure.js";
import { createW3CMappedError as createMappedError } from "../shared/options/w3c-client-options.js";

/** @internal */
export const KNOWN_ERROR_CODES = [
	E_TLS,
	E_HANDSHAKE_TIMEOUT,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STREAM_RESET,
	E_STOP_SENDING,
	E_QUEUE_FULL,
	E_BACKPRESSURE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	E_RATE_LIMITED,
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	E_INTERNAL,
] as const satisfies readonly ErrorCode[];
const KNOWN_ERROR_CODE_SET = new Set<ErrorCode>(KNOWN_ERROR_CODES);
/** @internal */
export const SUPPRESS_READY_REJECTION_WARN =
	process.env.WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN === "1";

/**
 * The public error for `err`: under its `code` when that is one of ours, and
 * `E_INTERNAL` for anything else.
 *
 * @internal
 */
export function toWebTransportError(
	err: unknown,
	strictW3CErrors?: boolean,
): WebTransportError {
	const { code, streamErrorCode } = (err ?? {}) as Partial<NativeFailure>;
	return createMappedError(
		KNOWN_ERROR_CODE_SET.has(code as ErrorCode)
			? (code as ErrorCode)
			: (E_INTERNAL as ErrorCode),
		err instanceof Error ? err.message : String(err),
		strictW3CErrors,
		{ streamErrorCode: streamErrorCode ?? null },
	);
}

/** @internal */
export function isSessionCloseError(err: unknown): boolean {
	const code = (err as { code?: unknown } | null)?.code;
	return code === E_SESSION_CLOSED || code === E_SESSION_IDLE_TIMEOUT;
}

/** @internal */
export function shouldRetryStreamOpen(err: unknown): boolean {
	const code = (err as { code?: unknown } | null)?.code;
	return (
		code === E_LIMIT_EXCEEDED ||
		code === E_QUEUE_FULL ||
		code === E_BACKPRESSURE_TIMEOUT
	);
}

/** @internal */
export function shouldSuppressInsecureSkipVerifyWarning(): boolean {
	const v = process.env.WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN;
	return v === "1" || v === "true" || v === "yes";
}

// Bun <=1.3.13 permanently retains one WritableStream + one rejection Error
// for every stream whose close() rejects — e.g. any peer that drops its
// receive half, which quinn surfaces as STOP_SENDING racing the close. A
// long-running server on such a runtime leaks until the OOM-killer fires.
// engines.bun is advisory (npm does not enforce the "bun" key), so the only
// reliable disclosure is at runtime.
const LEAKY_BUN_CEILING = "1.3.14";
let warnedLeakyBunRuntime = false;
/** @internal */
export function warnIfLeakyBunRuntime(): void {
	if (warnedLeakyBunRuntime) return;
	warnedLeakyBunRuntime = true;
	const v = process.env.WEBTRANSPORT_SUPPRESS_RUNTIME_VERSION_WARN;
	if (v === "1" || v === "true" || v === "yes") return;
	if (typeof Bun === "undefined" || typeof Bun.version !== "string") return;
	const parse = (s: string): number[] | null => {
		const parts = s.split(".").slice(0, 3);
		if (parts.length < 3 || parts.some((p) => !/^\d+$/.test(p))) return null;
		return parts.map(Number);
	};
	const actual = parse(Bun.version);
	const floor = parse(LEAKY_BUN_CEILING);
	if (!actual || !floor) return;
	const cmp =
		(actual[0] ?? 0) - (floor[0] ?? 0) ||
		(actual[1] ?? 0) - (floor[1] ?? 0) ||
		(actual[2] ?? 0) - (floor[2] ?? 0);
	if (cmp >= 0) return;
	console.warn(
		`[webtransport] warn: Bun ${Bun.version} leaks one WritableStream per stream whose close is rejected (fixed in Bun ${LEAKY_BUN_CEILING}); long-running servers will exhaust memory — upgrade the runtime`,
	);
}

/** @internal */
export function toCloseInfo(info: CloseInfo): WebTransportCloseInfo {
	const normalized = normalizeCloseInfo(info);
	return {
		closeCode: normalized.code,
		reason: normalized.reason,
	};
}
