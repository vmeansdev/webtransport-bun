import { normalizeCloseInfo } from "../close-info.js";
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
	peerStreamErrorCode,
	WebTransportError,
} from "../errors.js";
import type { CloseInfo, ErrorCode, WebTransportCloseInfo } from "../types.js";
import { createW3CMappedError as createMappedError } from "../w3c-client-options.js";

const E_CODE_RE = /^(E_[A-Z_]+)(?::|$)/;
/** Bun/Node often stringify napi errors as `GenericFailure, E_CODE: …`. */
const NAPI_STATUS_PREFIX_RE =
	/^(?:GenericFailure|Cancelled|InvalidArg|ObjectExpected|StringExpected|FunctionExpected|NumberExpected|BooleanExpected|ArrayExpected|Unknown|PendingException|EscapeCalledTwice|HandleScopeMismatch|CallbackScopeMismatch|QueueFull|Closing|BigintExpected|DateExpected|ArrayBufferExpected|DetachableArraybufferExpected|WouldDeadlock),\s*/u;
const E_CODE_TOKEN_RE = /\b(E_[A-Z_]+)\b/gu;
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
/** Wrapper codes that may nest a more specific causal E_* in the same message. */
const WRAPPER_ERROR_CODES = new Set<ErrorCode>([E_SESSION_CLOSED, E_INTERNAL]);
/** @internal */
export const SUPPRESS_LOG_CALLBACK_WARN =
	process.env.WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN === "1";
/** @internal */
export const SUPPRESS_READY_REJECTION_WARN =
	process.env.WEBTRANSPORT_SUPPRESS_READY_REJECTION_WARN === "1";

/** @internal */
export function knownCodeOrUndefined(
	value: string | undefined,
): ErrorCode | undefined {
	return value && KNOWN_ERROR_CODE_SET.has(value as ErrorCode)
		? (value as ErrorCode)
		: undefined;
}

/**
 * Extract a stable E_* from native/Bun error text. Prefers a causal code when a
 * wrapper like E_SESSION_CLOSED nests `connection closed by peer: E_LIMIT_EXCEEDED`.
 */
/** @internal */
export function extractMessageErrorCode(msg: string): ErrorCode | undefined {
	const withoutStatus = msg.replace(NAPI_STATUS_PREFIX_RE, "");
	const startCode = knownCodeOrUndefined(withoutStatus.match(E_CODE_RE)?.[1]);
	const tokens = [...withoutStatus.matchAll(E_CODE_TOKEN_RE)]
		.map((m) => knownCodeOrUndefined(m[1]))
		.filter((c): c is ErrorCode => c != null);
	const causal = [...tokens].reverse().find((c) => !WRAPPER_ERROR_CODES.has(c));
	if (startCode && WRAPPER_ERROR_CODES.has(startCode) && causal) {
		return causal;
	}
	return startCode ?? causal ?? tokens[0];
}

/** Message for a connect whose session closed before JavaScript took it. */
/** @internal */
export function connectRaceMessage(close: CloseInfo | undefined): string {
	const detail = close
		? `session closed during connect (code ${close.code ?? "none"}, reason ${JSON.stringify(close.reason ?? "")})`
		: "session closed during connect";
	const reasonCode = close?.reason
		? extractMessageErrorCode(close.reason)
		: undefined;
	return `${reasonCode ?? E_SESSION_CLOSED}: ${detail}`;
}

/** @internal */
export function toWebTransportError(
	err: unknown,
	strictW3CErrors?: boolean,
): WebTransportError {
	const explicitCode =
		err && typeof err === "object"
			? (err as { code?: unknown }).code
			: undefined;
	const knownExplicitCode =
		typeof explicitCode === "string" &&
		KNOWN_ERROR_CODE_SET.has(explicitCode as ErrorCode)
			? (explicitCode as ErrorCode)
			: undefined;
	const msg = err instanceof Error ? err.message : String(err);
	const streamErrorCode =
		err instanceof WebTransportError && err.streamErrorCode !== null
			? err.streamErrorCode
			: peerStreamErrorCode(msg);
	return createMappedError(
		knownExplicitCode ??
			extractMessageErrorCode(msg) ??
			(E_INTERNAL as ErrorCode),
		// The N-API status the host prepends ("GenericFailure, ") is not ours.
		msg.replace(NAPI_STATUS_PREFIX_RE, ""),
		strictW3CErrors,
		{ streamErrorCode },
	);
}

/** @internal */
export function isSessionCloseError(err: unknown): boolean {
	const mapped = toWebTransportError(err);
	if (
		mapped.code === E_SESSION_CLOSED ||
		mapped.code === E_SESSION_IDLE_TIMEOUT
	) {
		return true;
	}
	const msg = err instanceof Error ? err.message : String(err);
	const lower = msg.toLowerCase();
	// Native transports can report close without E_* code (e.g. "connection locally closed").
	return (
		lower.includes("connection locally closed") ||
		lower.includes("connection closed by peer")
	);
}

/** @internal */
export function shouldRetryStreamOpen(err: unknown): boolean {
	const mapped = toWebTransportError(err);
	return (
		mapped.code === E_LIMIT_EXCEEDED ||
		mapped.code === E_QUEUE_FULL ||
		mapped.code === E_BACKPRESSURE_TIMEOUT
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
