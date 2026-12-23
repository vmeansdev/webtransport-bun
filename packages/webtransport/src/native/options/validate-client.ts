import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../shared/errors.js";
import {
	assertBooleanOption,
	isPlainOptionsObject,
} from "../../shared/options/options.js";
import { validateServerCertificateHashEntries } from "../../shared/options/server-certificate-hashes.js";
import type { ErrorCode } from "../../shared/types.js";
import {
	createW3CMappedError as createMappedError,
	validateW3CClientOptions,
	type W3CClientOptionSurface,
} from "../../shared/options/w3c-client-options.js";
import type {
	ClientOptions,
	WebTransportClientOptions,
} from "../types/types-client-options.js";
import type { BufferSource } from "../types/types-session.js";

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

type ClientTls = {
	caPem?: string | Uint8Array;
	insecureSkipVerify?: boolean;
	serverName?: string;
};

function invalidClientOption(message: string, strictW3CErrors?: boolean) {
	return createMappedError(
		E_INVALID_ARGUMENT as ErrorCode,
		`E_INVALID_ARGUMENT: ${message}`,
		strictW3CErrors,
	);
}

/**
 * Only an omitted `serverName` or `caPem` means "none": anything present must
 * be usable, or the connect would silently fall back to the URL host or the
 * platform roots. Reject oversized ASCII DNS names before the handshake
 * clock starts. The addon validates the normalized name, including IDNA.
 */
function validateClientTls(
	tls: ClientTls | undefined,
	strictW3CErrors?: boolean,
): void {
	// connect()'s key check has already refused a null `tls`; the W3C
	// constructor reaches here with it and refuses it as it does `limits`.
	if (tls !== undefined && !isPlainOptionsObject(tls)) {
		throw invalidClientOption("tls must be an object", strictW3CErrors);
	}
	assertBooleanOption(
		tls?.insecureSkipVerify,
		"tls.insecureSkipVerify",
		strictW3CErrors,
	);
	const serverName: unknown = tls?.serverName;
	if (
		serverName !== undefined &&
		(typeof serverName !== "string" || serverName.length === 0)
	) {
		throw invalidClientOption(
			"tls.serverName must be a non-empty string",
			strictW3CErrors,
		);
	}
	// In this ASCII subset URL normalization cannot change label lengths.
	// Keep escaped and international names on the native normalization path.
	if (typeof serverName === "string" && /^[a-zA-Z0-9._-]+$/.test(serverName)) {
		const name = serverName.endsWith(".")
			? serverName.slice(0, -1)
			: serverName;
		if (
			name.length > 253 ||
			name.split(".").some((label) => label.length > 63)
		) {
			throw invalidClientOption(
				`invalid serverName for SNI: ${serverName}`,
				strictW3CErrors,
			);
		}
	}
	const caPem: unknown = tls?.caPem;
	if (caPem === undefined) return;
	if (
		!(typeof caPem === "string" || caPem instanceof Uint8Array) ||
		caPem.length === 0
	) {
		throw invalidClientOption(
			"tls.caPem must be a non-empty string or Uint8Array",
			strictW3CErrors,
		);
	}
	// Skipping verification would silently drop the CA, as it would a pin.
	if (tls?.insecureSkipVerify === true) {
		throw invalidClientOption(
			"tls.caPem and tls.insecureSkipVerify are mutually exclusive",
			strictW3CErrors,
		);
	}
}

/**
 * The one client-option validator behind both `connect()` and
 * `new WebTransport()`: the W3C surface shared with the wasm facade, then the
 * options only the native client reads. `enable0Rtt` is not here: only
 * `connect()` takes it, and the W3C constructor ignores it like any key it
 * does not declare.
 *
 * @internal
 */
export function validateClientOptions(
	opts: (W3CClientOptionSurface & { tls?: ClientTls }) | undefined,
	strictW3CErrors?: boolean,
): void {
	if (!opts) return;
	validateW3CClientOptions(opts, strictW3CErrors);
	validateClientTls(opts.tls, strictW3CErrors);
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
		// Skipping verification would silently drop the pin, so a wrong
		// certificate would connect.
		if (
			opts.serverCertificateHashes.length > 0 &&
			opts.tls?.insecureSkipVerify === true
		) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				"E_INVALID_ARGUMENT: serverCertificateHashes and tls.insecureSkipVerify are mutually exclusive",
				strictW3CErrors,
			);
		}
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
