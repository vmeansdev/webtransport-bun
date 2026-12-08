/**
 * Shared W3C WebTransport constructor-option validation.
 * Used by the native facade and the wasm facade so option errors stay aligned.
 */

import {
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SERVER_CLOSING,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "./errors.js";
import type { ErrorCode, WebTransportCongestionControl } from "./types.js";

/** The `/wasm` name of {@link WebTransportCongestionControl}. */
export type W3CCongestionControl = WebTransportCongestionControl;
export type W3CDatagramsReadableType = "bytes" | "default";

export type W3CClientOptionSurface = {
	strictW3CErrors?: boolean;
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	congestionControl?: W3CCongestionControl;
	datagramsReadableType?: W3CDatagramsReadableType;
	serverCertificateHashes?: Array<{
		algorithm: "sha-256";
		value: ArrayBuffer | ArrayBufferView;
	}>;
};

const VALID_CONGESTION = new Set<string>([
	"default",
	"throughput",
	"low-latency",
]);
const VALID_DATAGRAMS_READABLE_TYPE = new Set<string>(["bytes", "default"]);

/**
 * The DOMException name `strictW3CErrors` gives an `E_*` code.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function normalizeW3CBrowserName(code: ErrorCode): string | undefined {
	switch (code) {
		case E_INVALID_ARGUMENT:
			return "TypeError";
		case E_UNSUPPORTED_ARGUMENT:
			return "NotSupportedError";
		case E_TLS:
			return "NetworkError";
		case E_HANDSHAKE_TIMEOUT:
		case E_BACKPRESSURE_TIMEOUT:
			return "TimeoutError";
		case E_SESSION_CLOSED:
		case E_SESSION_IDLE_TIMEOUT:
			return "InvalidStateError";
		case E_STREAM_RESET:
		case E_STOP_SENDING:
			return "AbortError";
		case E_LIMIT_EXCEEDED:
		case E_QUEUE_FULL:
		case E_RATE_LIMITED:
			return "QuotaExceededError";
		case E_INTERNAL:
			return "OperationError";
		case E_SERVER_CLOSING:
			// Close reason only, never a thrown WebTransportError.code, so it
			// has no browser name to map to. Listed explicitly rather than left
			// to `default` so the exhaustiveness check keeps its teeth.
			return undefined;
		case "E_SINK_ACTIVE":
		case "E_SINK_ALREADY_OPEN":
		case "E_SINK_BAD_BUFFER":
		case "E_SINK_BAD_OPTIONS":
		case "E_SINK_CLOSED":
		case "E_SINK_FRAME_FAULT":
		case "E_SINK_INTERNAL":
		case "E_SINK_LIMIT":
		case "E_SINK_OVERSIZED":
		case "E_SINK_READ_ACTIVE":
		case "E_SINK_STALLED":
			// Experimental stream-sink codes: the sink throws them as plain
			// Errors or records them in its ring, never through the W3C facade,
			// so they have no browser name either.
			return undefined;
		default: {
			const _exhaustive: never = code;
			void _exhaustive;
			return undefined;
		}
	}
}

/**
 * Name an existing error as `strictW3CErrors` asks, preserving its stable
 * code, message, source and stream code: the mapping table's browser name
 * when strict, `WebTransportError` otherwise (an error named by a strict
 * session reaches a non-strict facade as `WebTransportError`). Returns the
 * error untouched when it is not a `WebTransportError`, when the code has no
 * browser name, or when the name already matches — so both backends reach
 * browser-style names through this one mapper.
 *
 * Deliberately NOT on the frozen `/wasm` surface, unlike its siblings
 * {@link normalizeW3CBrowserName} and {@link createW3CMappedError}: those let
 * consumers translate codes and construct browser-named errors; this one is
 * the backends' internal decoration seam applied at the throw sites, and
 * exporting it would freeze an implementation detail into the 1.0 contract.
 */
export function withW3CBrowserName(
	error: unknown,
	strictW3CErrors?: boolean,
): unknown {
	if (!(error instanceof WebTransportError)) return error;
	const browserName =
		strictW3CErrors === true ? normalizeW3CBrowserName(error.code) : undefined;
	if (error.name === (browserName ?? "WebTransportError")) return error;
	if (strictW3CErrors === true && !browserName) return error;
	return new WebTransportError(error.code, error.message, {
		browserName,
		source: error.source,
		streamErrorCode: error.streamErrorCode,
	});
}

/**
 * A `WebTransportError` named as `strictW3CErrors` asks.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function createW3CMappedError(
	code: ErrorCode,
	message: string,
	strictW3CErrors?: boolean,
	options?: { streamErrorCode?: number | null },
): WebTransportError {
	const browserName =
		strictW3CErrors === true ? normalizeW3CBrowserName(code) : undefined;
	return new WebTransportError(code, message, {
		browserName,
		streamErrorCode: options?.streamErrorCode,
	});
}

/**
 * Validate W3C-shaped constructor options. Throws stable E_* (and optional
 * browser names) — never silently ignores unknown/invalid values for the
 * declared option surface.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function validateW3CClientOptions(
	opts?: W3CClientOptionSurface,
	strictW3CErrors?: boolean,
): void {
	if (!opts) return;
	const strict = strictW3CErrors ?? opts.strictW3CErrors;
	if (
		opts.allowPooling !== undefined &&
		typeof opts.allowPooling !== "boolean"
	) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: allowPooling must be a boolean",
			strict,
		);
	}
	if (
		opts.requireUnreliable !== undefined &&
		typeof opts.requireUnreliable !== "boolean"
	) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: requireUnreliable must be a boolean",
			strict,
		);
	}
	if (
		opts.congestionControl !== undefined &&
		!VALID_CONGESTION.has(opts.congestionControl)
	) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${opts.congestionControl}"`,
			strict,
		);
	}
	if (
		opts.datagramsReadableType !== undefined &&
		!VALID_DATAGRAMS_READABLE_TYPE.has(opts.datagramsReadableType)
	) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: datagramsReadableType must be "bytes" or "default", got "${opts.datagramsReadableType}"`,
			strict,
		);
	}
	if (opts.serverCertificateHashes !== undefined) {
		if (!Array.isArray(opts.serverCertificateHashes)) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: serverCertificateHashes must be an array",
				strict,
			);
		}
		if (opts.serverCertificateHashes.length === 0) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: serverCertificateHashes must be a non-empty array",
				strict,
			);
		}
		if (opts.allowPooling === true) {
			// W3C mandates NotSupportedError for this combination.
			throw createW3CMappedError(
				E_UNSUPPORTED_ARGUMENT,
				"E_UNSUPPORTED_ARGUMENT: serverCertificateHashes cannot be used with allowPooling=true",
				true,
			);
		}
	}
}

/** The keys of one `serverCertificateHashes` entry. @internal */
export const SERVER_CERTIFICATE_HASH_KEYS = ["algorithm", "value"] as const;

/**
 * The entries of a `serverCertificateHashes` array {@link validateW3CClientOptions}
 * has already accepted as a non-empty array: each must be a 32-byte SHA-256
 * digest. Both engines pin with these checks.
 *
 * @internal
 */
export function validateServerCertificateHashEntries(
	arr: ReadonlyArray<{ algorithm: string; value: unknown }>,
	strictW3CErrors?: boolean,
): void {
	for (const entry of arr) {
		if (entry.algorithm !== "sha-256") {
			throw createW3CMappedError(
				E_UNSUPPORTED_ARGUMENT,
				`E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm "sha-256", got "${entry.algorithm}"`,
				strictW3CErrors,
			);
		}
		if (
			!(entry.value instanceof ArrayBuffer) &&
			!ArrayBuffer.isView(entry.value)
		) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
				strictW3CErrors,
			);
		}
		if (entry.value.byteLength !== 32) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				`E_INVALID_ARGUMENT: serverCertificateHashes sha-256 value must be exactly 32 bytes, got ${entry.value.byteLength}`,
				strictW3CErrors,
			);
		}
	}
}

/**
 * The options a W3C facade wrapping an existing session can apply: both shape
 * only the facade. Everything else on the connect-time surface shapes the
 * connection, which already exists.
 */
export type W3CWrapOptions = {
	strictW3CErrors?: boolean;
	datagramsReadableType?: W3CDatagramsReadableType;
};

const CONNECT_TIME_OPTION_KEYS = [
	"serverCertificateHashes",
	"allowPooling",
	"requireUnreliable",
	"congestionControl",
	"tls",
	"limits",
] as const;

/**
 * Validate the options of `new WebTransport(session, options)` /
 * `new WasmWebTransport(session, options)`. A connect-time option is refused
 * with `E_INVALID_ARGUMENT` rather than echoed by a getter while nothing
 * applies it; unknown keys are ignored, as on the URL constructor.
 */
export function validateW3CWrapOptions(opts?: W3CWrapOptions): void {
	if (!opts) return;
	const strict = opts.strictW3CErrors;
	for (const key of CONNECT_TIME_OPTION_KEYS) {
		if ((opts as Record<string, unknown>)[key] !== undefined) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				`E_INVALID_ARGUMENT: ${key} cannot apply to an existing session; pass it when connecting`,
				strict,
			);
		}
	}
	validateW3CClientOptions(
		{
			strictW3CErrors: opts.strictW3CErrors,
			datagramsReadableType: opts.datagramsReadableType,
		},
		strict,
	);
}
