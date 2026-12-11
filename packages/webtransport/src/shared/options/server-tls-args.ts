// Argument checks for the server TLS methods (`updateCert`, `updateTls`,
// `replaceSniCerts`, `upsertSniCert`, `removeSniCert`, `setUnknownSniPolicy`)
// and the server-only `tls` refusals, shared by the native and wasm servers so
// one malformed argument gets one code on both: `E_INVALID_ARGUMENT` for a
// wrong type or a missing required value, `E_UNSUPPORTED_ARGUMENT` for an
// option a server cannot honor. Pure: loads no addon and no `node:` module.

import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "../errors.js";
import { isPlainOptionsObject } from "./options.js";

function refuse(code: ErrorCode, message: string): never {
	throw new WebTransportError(code, `${code}: ${message}`);
}

/** `<path> must be <expected>`, or `<path> must not be null` for a `null`. */
function wrongType(value: unknown, path: string, expected: string): never {
	refuse(
		E_INVALID_ARGUMENT,
		`${path} must ${value === null ? "not be null" : `be ${expected}`}`,
	);
}

/** The method's argument itself must be an object. */
export function assertTlsArgumentObject(value: unknown, path: string): void {
	if (!isPlainOptionsObject(value)) wrongType(value, path, "an object");
}

/** A PEM field: omitted, a string or a `Uint8Array`. */
export function assertPemArgument(value: unknown, path: string): void {
	if (value == null || typeof value === "string") return;
	if (value instanceof Uint8Array) return;
	refuse(E_INVALID_ARGUMENT, `${path} must be a string or Uint8Array`);
}

export function assertServerNameArgument(value: unknown, path: string): void {
	if (typeof value !== "string") wrongType(value, path, "a string");
}

/** One SNI entry: `serverName` a string, the PEM fields strings or bytes. */
export function assertSniEntryArgument(value: unknown, path: string): void {
	assertTlsArgumentObject(value, path);
	const entry = value as Record<string, unknown>;
	assertServerNameArgument(entry.serverName, `${path}.serverName`);
	assertPemArgument(entry.certPem, `${path}.certPem`);
	assertPemArgument(entry.keyPem, `${path}.keyPem`);
}

/** An SNI entry list; `undefined` passes unless the list is `required`. */
export function assertSniEntriesArgument(
	value: unknown,
	path: string,
	required = false,
): void {
	if (value === undefined && !required) return;
	if (!Array.isArray(value)) wrongType(value, path, "an array");
	value.forEach((entry, index) => {
		assertSniEntryArgument(entry, `${path}[${index}]`);
	});
}

export function assertSniRemoveArgument(value: unknown, path: string): void {
	if (value === undefined) return;
	if (!Array.isArray(value)) wrongType(value, path, "an array");
	value.forEach((name, index) => {
		assertServerNameArgument(name, `${path}[${index}]`);
	});
}

/** `"reject"` or `"default"`; `undefined` passes unless `required`. */
export function validateUnknownSniPolicy(
	policy: unknown,
	required = false,
): void {
	if (policy === undefined && !required) return;
	if (policy === null) wrongType(policy, "unknownSniPolicy", "");
	if (policy !== "reject" && policy !== "default") {
		refuse(
			E_INVALID_ARGUMENT,
			`unknownSniPolicy must be "reject" or "default", got ${JSON.stringify(policy) ?? String(policy)}`,
		);
	}
}

export function hasPemText(value: unknown): boolean {
	if (typeof value === "string") return value.trim().length > 0;
	return value instanceof Uint8Array && value.byteLength > 0;
}

/** PEM text of a `string | Uint8Array` option; `""` when absent. */
export function decodePem(value: unknown): string {
	if (value == null) return "";
	return typeof value === "string"
		? value
		: new TextDecoder().decode(value as Uint8Array);
}

/**
 * A server PEM pair given whole or not at all (an empty or blank half counts
 * as omitted). Returns whether it was given.
 */
export function assertPemPairComplete(
	certPem: unknown,
	keyPem: unknown,
): boolean {
	const hasCert = decodePem(certPem).trim().length > 0;
	if (hasCert !== decodePem(keyPem).trim().length > 0)
		refuse(
			E_INVALID_ARGUMENT,
			"certPem and keyPem must both be set or both omitted",
		);
	return hasCert;
}

/** `updateCert()` replaces the default pair, so it needs both halves. */
export function assertCertPairArgument(tls: unknown): void {
	assertTlsArgumentObject(tls, "tls");
	const { certPem, keyPem } = tls as Record<string, unknown>;
	assertPemArgument(certPem, "certPem");
	assertPemArgument(keyPem, "keyPem");
	if (!hasPemText(certPem) || !hasPemText(keyPem))
		refuse(E_INVALID_ARGUMENT, "certPem and keyPem must both be set");
}

/** Every field of an `updateTls()` argument, after its key check. */
export function assertTlsUpdateArgument(tls: unknown): void {
	const update = tls as Record<string, unknown>;
	assertPemArgument(update.caPem, "caPem");
	assertPemArgument(update.certPem, "certPem");
	assertPemArgument(update.keyPem, "keyPem");
	assertSniEntriesArgument(update.sni, "sni");
	assertSniEntriesArgument(update.sniUpsert, "sniUpsert");
	assertSniRemoveArgument(update.sniRemove, "sniRemove");
	validateUnknownSniPolicy(update.unknownSniPolicy);
}

/**
 * A server selects certificates by SNI; `serverName` is the client's. A `null`
 * is left to the key check, which refuses it as `null` like any other option.
 */
export function assertNoServerName(tls: unknown, path: string): void {
	if (
		isPlainOptionsObject(tls) &&
		Object.hasOwn(tls, "serverName") &&
		tls.serverName != null
	) {
		refuse(
			E_UNSUPPORTED_ARGUMENT,
			`${path}serverName is client-only (the SNI a client sends); a server selects certificates by SNI through ${path}sni`,
		);
	}
}

/**
 * No server verifies client certificates yet. Native refuses a non-empty
 * `caPem` in the addon with this code; the wasm server refuses it here. A
 * wrong-typed value is still a malformed option, not an empty one.
 */
export function assertNoServerCaPem(tls: unknown, path: string): void {
	if (!isPlainOptionsObject(tls)) return;
	assertPemArgument(tls.caPem, `${path}caPem`);
	if (hasPemText(tls.caPem)) {
		refuse(E_UNSUPPORTED_ARGUMENT, `server ${path}caPem is not supported yet`);
	}
}
