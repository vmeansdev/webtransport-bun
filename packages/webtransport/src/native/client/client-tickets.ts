import { E_INVALID_ARGUMENT, WebTransportError } from "../../shared/errors.js";
import { getNativeOrThrow } from "../addon.js";
import { toWebTransportError } from "../error-helpers.js";
import {
	assertClientBooleanOptions,
	assertClientOptionKeys,
} from "../options/option-keys.js";
import {
	mapServerCertificateHashes,
	validateClientOptions,
} from "../options/validate-client.js";
import type { ClientOptions } from "../types/types-client-options.js";

/** @internal The client `tls` options as the addon reads them. */
export function mapClientTlsOptions(tls: ClientOptions["tls"]):
	| {
			insecureSkipVerify: boolean;
			caPem: string | undefined;
			serverName: string | undefined;
	  }
	| undefined {
	if (!tls) return undefined;
	return {
		insecureSkipVerify: tls.insecureSkipVerify ?? false,
		caPem: tls.caPem
			? typeof tls.caPem === "string"
				? tls.caPem
				: new TextDecoder().decode(tls.caPem)
			: undefined,
		serverName: tls.serverName,
	};
}

/** `connect()`'s checks of the options, then a string positional argument. */
function assertVaultArguments(
	opts: ClientOptions | undefined,
	name: string,
	value: unknown,
	optional: boolean,
): void {
	assertClientOptionKeys(opts);
	assertClientBooleanOptions(opts);
	validateClientOptions(opts, opts?.strictW3CErrors);
	if (typeof value === "string" || (optional && value === undefined)) return;
	throw new WebTransportError(
		E_INVALID_ARGUMENT,
		`E_INVALID_ARGUMENT: ${name} must ${optional && value === null ? "not be null" : "be a string"}`,
	);
}

/** JSON identity payload the native 0-RTT vault keys client state by. */
function clientIdentityOptsJson(opts?: ClientOptions): string {
	return JSON.stringify({
		tls: mapClientTlsOptions(opts?.tls),
		serverCertificateHashes: mapServerCertificateHashes(
			opts?.serverCertificateHashes,
		),
	});
}

/**
 * Drain this process's in-memory 0-RTT tickets for a client identity
 * (optionally scoped to one server name) into an opaque vault. Returns a
 * token to pass to {@link importTicketVault}, or null when there is nothing
 * to export. Tokens reference live in-process state only — they are NOT
 * durable and mean nothing after a process restart.
 *
 * Only the identity fields of `opts` (`tls`, `serverCertificateHashes`) are
 * read. The other {@link ClientOptions} keys, `log` and `debug` included, are
 * accepted so the object passed to {@link connect} can be passed here too; they
 * do nothing here, and nothing is logged.
 */
export function exportTicketVault(
	opts?: ClientOptions,
	serverName?: string,
): string | null {
	const native = getNativeOrThrow();
	assertVaultArguments(opts, "serverName", serverName, true);
	if (typeof native.exportZeroRttVault !== "function") return null;
	// The addon is the one judge of a valid name; its refusal (an invalid
	// `serverName` is E_INVALID_ARGUMENT) reaches the caller with its code.
	try {
		return native.exportZeroRttVault(
			clientIdentityOptsJson(opts),
			serverName ?? null,
		);
	} catch (err) {
		throw toWebTransportError(err);
	}
}

/**
 * Import a vault previously produced by {@link exportTicketVault} into a
 * client identity's ticket store. Consumes the token; returns false when the
 * token is unknown or already used. Reads `opts` as {@link exportTicketVault}
 * does: identity fields only, nothing logged.
 */
export function importTicketVault(
	token: string,
	opts?: ClientOptions,
): boolean {
	const native = getNativeOrThrow();
	assertVaultArguments(opts, "token", token, false);
	if (typeof native.importZeroRttVault !== "function") return false;
	try {
		return native.importZeroRttVault(clientIdentityOptsJson(opts), token);
	} catch (err) {
		throw toWebTransportError(err);
	}
}
