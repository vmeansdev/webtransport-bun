import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../errors.js";
import type { ErrorCode } from "../types.js";
import {
	createW3CMappedError as createMappedError,
	validateW3CClientOptions,
	type W3CClientOptionSurface,
} from "../w3c-client-options.js";
import type {
	ClientOptions,
	WebTransportClientOptions,
} from "./types-client-options.js";
import type { BufferSource } from "./types-session.js";
import {
	VALID_CONGESTION,
	validateLimitsShape,
	validateQpackOptions,
} from "./validate-limits.js";

/** @internal */
export function validateConnectUrl(
	url: string,
	strictW3CErrors?: boolean,
): void {
	let parsed: URL;
	try {
		parsed = new URL(url);
	} catch (err) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: connect URL is invalid: ${
				err instanceof Error ? err.message : String(err)
			}`,
			strictW3CErrors,
		);
	}
	if (parsed.protocol !== "https:") {
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			`E_UNSUPPORTED_ARGUMENT: connect only supports https URLs, got ${parsed.protocol}`,
			strictW3CErrors,
		);
	}
	if (!parsed.hostname) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: connect URL must include a host",
			strictW3CErrors,
		);
	}
}

/**
 * `new WebTransport(url)` URL rules (W3C 6.2): an unparsable URL, a non-https
 * scheme and a fragment all throw synchronously. The stable `E_*` code is kept;
 * with `strictW3CErrors` the error is named `SyntaxError`, as the draft says.
 * `connect()` keeps using {@link validateConnectUrl} alone (async, no fragment
 * rule), so its behaviour is unchanged.
 */
/** @internal */
export function validateW3CConstructorUrl(
	url: string,
	strictW3CErrors?: boolean,
): void {
	const asSyntaxError = (err: WebTransportError): WebTransportError =>
		strictW3CErrors === true
			? new WebTransportError(err.code, err.message, {
					browserName: "SyntaxError",
				})
			: err;
	try {
		validateConnectUrl(url);
	} catch (err) {
		throw err instanceof WebTransportError ? asSyntaxError(err) : err;
	}
	if (url.includes("#")) {
		throw asSyntaxError(
			createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: WebTransport URL must not contain a fragment",
			),
		);
	}
}

/**
 * The entries of a `serverCertificateHashes` array the shared W3C validator has
 * already accepted as a non-empty array: only the native pin path reads them.
 */
/** @internal */
export function validateServerCertificateHashEntries(
	arr: ReadonlyArray<{ algorithm: string; value: unknown }>,
	strictW3CErrors?: boolean,
): void {
	for (const entry of arr) {
		if (entry.algorithm !== "sha-256") {
			throw createMappedError(
				E_UNSUPPORTED_ARGUMENT as ErrorCode,
				`E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm "sha-256", got "${entry.algorithm}"`,
				strictW3CErrors,
			);
		}
		if (
			!(entry.value instanceof ArrayBuffer) &&
			!ArrayBuffer.isView(entry.value)
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
				strictW3CErrors,
			);
		}
		// A SHA-256 digest is exactly 32 bytes. The previous check inspected
		// `entry` (the wrapper) for a `byteLength` it never has, so empty or
		// malformed hashes passed straight through to the native pin path.
		if (entry.value.byteLength !== 32) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: serverCertificateHashes sha-256 value must be exactly 32 bytes, got ${entry.value.byteLength}`,
				strictW3CErrors,
			);
		}
	}
}

/** @internal */
export function bufferSourceToUint8(value: BufferSource): Uint8Array {
	if (value instanceof ArrayBuffer) return new Uint8Array(value);
	if (ArrayBuffer.isView(value)) {
		return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
	}
	throw new WebTransportError(
		E_INVALID_ARGUMENT as ErrorCode,
		"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
	);
}

/** @internal */
export function mapServerCertificateHashes(
	hashes?: Array<{ algorithm: "sha-256"; value: BufferSource }>,
): Array<{ algorithm: "sha-256"; value: number[] }> | undefined {
	if (hashes === undefined) return;
	return hashes.map((entry) => ({
		algorithm: entry.algorithm,
		value: Array.from(bufferSourceToUint8(entry.value)),
	}));
}

/** @internal */
export function validateClientOptions(
	opts:
		| (W3CClientOptionSurface & {
				enable0Rtt?: unknown;
				tls?: { caPem?: string | Uint8Array };
		  })
		| undefined,
	strictW3CErrors?: boolean,
): void {
	if (!opts) return;
	validateW3CClientOptions(opts, strictW3CErrors);
	if (opts.serverCertificateHashes !== undefined) {
		validateServerCertificateHashEntries(
			opts.serverCertificateHashes,
			strictW3CErrors,
		);
		// Trust is either a pin or a CA chain, never both (the wasm engine
		// refuses the same pair).
		if (opts.serverCertificateHashes.length > 0 && opts.tls?.caPem?.length) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes and tls.caPem are mutually exclusive",
				strictW3CErrors,
			);
		}
	}
	if (opts.enable0Rtt !== undefined && typeof opts.enable0Rtt !== "boolean") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: enable0Rtt must be a boolean",
			strictW3CErrors,
		);
	}
	if (opts.enable0Rtt === true && opts.allowPooling === true) {
		// Pooling reuses live connections, while 0-RTT and its
		// has0Rtt/accepted0Rtt reporting are per handshake.
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
			strictW3CErrors,
		);
	}
}

/** @internal */
export function mapToClientOptions(
	opts?: WebTransportClientOptions,
): ClientOptions {
	if (!opts) return {};
	validateClientOptions(opts, opts.strictW3CErrors);
	return {
		tls: opts.tls,
		limits: opts.limits,
		congestionControl: opts.congestionControl,
		strictW3CErrors: opts.strictW3CErrors,
		serverCertificateHashes: opts.serverCertificateHashes,
		allowPooling: opts.allowPooling,
		requireUnreliable: opts.requireUnreliable,
	};
}
