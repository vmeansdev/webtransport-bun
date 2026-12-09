import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownEntryKeys,
	assertKnownKeys,
	assertRequiredContainer,
	optionKeys,
} from "../../shared/options/options.js";
import { SERVER_CERTIFICATE_HASH_KEYS } from "../../shared/options/server-certificate-hashes.js";
import { assertNoServerName } from "../../shared/options/server-tls-args.js";
import type { RateLimitOptions } from "../../shared/types.js";
import type { ClientOptions } from "../types/types-client-options.js";
import type {
	EgressPacerOptions,
	LimitsOptions,
} from "../types/types-limits.js";
import type { WebTransportServer } from "../types/types-server.js";
import type { ServerOptions } from "../types/types-server-options.js";
import type {
	ServerTlsOptions,
	ServerTlsSniEntry,
	ServerTlsUpdate,
} from "../types/types-tls.js";

export const SERVER_OPTION_KEYS = optionKeys<ServerOptions>()([
	"host",
	"port",
	"tls",
	"limits",
	"rateLimits",
	"congestionControl",
	"enable0Rtt",
	"allowEarlySession",
	"qpackMaxTableCapacity",
	"enableDynamicQpack",
	"reusePort",
	"quicLb",
	"reusePortSteering",
	"egressPacer",
	"onSession",
	"log",
	"debug",
]);
// `caPem` and `serverName` are not part of ServerTlsOptions, but they stay
// known keys so that passing one gets the specific E_UNSUPPORTED_ARGUMENT
// rather than "unknown option".
export const SERVER_TLS_OPTION_KEYS = [
	...optionKeys<ServerTlsOptions>()([
		"certPem",
		"keyPem",
		"sni",
		"unknownSniPolicy",
		"allowSelfSigned",
	]),
	"caPem",
	"serverName",
];
export const SNI_ENTRY_KEYS = optionKeys<ServerTlsSniEntry>()([
	"serverName",
	"certPem",
	"keyPem",
]);
// `caPem` and `serverName` are not part of the update type, but they stay
// known keys so that passing one gets the specific E_UNSUPPORTED_ARGUMENT, as
// on createServer (native's for `caPem`, assertNoServerName's for `serverName`).
export const SERVER_TLS_UPDATE_KEYS = [
	...optionKeys<ServerTlsUpdate>()([
		"certPem",
		"keyPem",
		"sni",
		"sniUpsert",
		"sniRemove",
		"unknownSniPolicy",
	]),
	"caPem",
	"serverName",
];
export const CERT_UPDATE_KEYS = optionKeys<
	Parameters<WebTransportServer["updateCert"]>[0]
>()(["certPem", "keyPem"]);
export const LIMITS_OPTION_KEYS = optionKeys<LimitsOptions>()([
	"maxSessions",
	"maxHandshakesInFlight",
	"maxStreamsPerSessionBidi",
	"maxStreamsPerSessionUni",
	"maxStreamsGlobal",
	"maxDatagramSize",
	"maxQueuedBytesGlobal",
	"maxQueuedBytesPerSession",
	"maxQueuedBytesPerStream",
	"streamReceiveWindow",
	"receiveWindow",
	"sendWindow",
	"backpressureTimeoutMs",
	"handshakeTimeoutMs",
	"idleTimeoutMs",
	"keepAliveIntervalMs",
	"streamIdleWarningMs",
]);
export const RATE_LIMIT_OPTION_KEYS = optionKeys<RateLimitOptions>()([
	"handshakesPerSec",
	"handshakesBurst",
	"handshakesBurstPerPrefix",
	"streamsPerSec",
	"streamsBurst",
	"datagramsPerSec",
	"datagramsBurst",
]);
export const EGRESS_PACER_OPTION_KEYS = optionKeys<EgressPacerOptions>()([
	"pps",
	"clump",
	"queueMs",
]);
export const REUSE_PORT_STEERING_OPTION_KEYS = optionKeys<
	NonNullable<ServerOptions["reusePortSteering"]>
>()(["sockArrayPinPath", "key", "attachProgPinPath"]);
export const CLIENT_OPTION_KEYS = optionKeys<ClientOptions>()([
	"tls",
	"limits",
	"log",
	"debug",
	"serverCertificateHashes",
	"congestionControl",
	"allowPooling",
	"requireUnreliable",
	"strictW3CErrors",
	"enable0Rtt",
	"qpackMaxTableCapacity",
	"enableDynamicQpack",
]);
export const CLIENT_TLS_OPTION_KEYS = optionKeys<
	NonNullable<ClientOptions["tls"]>
>()(["caPem", "serverName", "insecureSkipVerify"]);

/**
 * Refuse unknown keys in `createServer` options and the nested objects whose
 * key lists live here; `quicLb`, `egressPacer` and `reusePortSteering` check
 * theirs in their own validators.
 */
export function assertServerOptionKeys(opts: ServerOptions): void {
	assertRequiredContainer(opts);
	assertRequiredContainer(opts.tls, "tls");
	assertKnownKeys(opts, SERVER_OPTION_KEYS);
	assertKnownKeys(opts.tls, SERVER_TLS_OPTION_KEYS, "tls");
	assertNoServerName(opts.tls, "tls.");
	assertKnownEntryKeys(opts.tls?.sni, SNI_ENTRY_KEYS, "tls.sni");
	assertKnownKeys(opts.limits, LIMITS_OPTION_KEYS, "limits");
	assertKnownKeys(opts.rateLimits, RATE_LIMIT_OPTION_KEYS, "rateLimits");
}

export function assertServerBooleanOptions(opts: ServerOptions): void {
	assertFunctionOption(opts.onSession, "onSession", true);
	assertFunctionOption(opts.log, "log", false);
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.enable0Rtt, "enable0Rtt");
	assertBooleanOption(opts.allowEarlySession, "allowEarlySession");
	assertBooleanOption(opts.enableDynamicQpack, "enableDynamicQpack");
	assertBooleanOption(opts.reusePort, "reusePort");
	assertBooleanOption(opts.debug, "debug");
}

/**
 * The boolean options `connect()` and the ticket-vault functions read that the
 * shared client validator does not check. Not applied on the
 * `new WebTransport()` path, which keeps its own option rules
 * (docs/PARITY_MATRIX.md).
 */
export function assertClientBooleanOptions(
	opts: ClientOptions | undefined,
): void {
	const strict = opts?.strictW3CErrors === true;
	assertBooleanOption(opts?.strictW3CErrors, "strictW3CErrors");
	assertBooleanOption(
		opts?.tls?.insecureSkipVerify,
		"tls.insecureSkipVerify",
		strict,
	);
	assertBooleanOption(opts?.allowPooling, "allowPooling", strict);
	assertBooleanOption(opts?.requireUnreliable, "requireUnreliable", strict);
	assertBooleanOption(opts?.enable0Rtt, "enable0Rtt", strict);
	assertBooleanOption(opts?.enableDynamicQpack, "enableDynamicQpack", strict);
	assertBooleanOption(opts?.debug, "debug", strict);
	assertFunctionOption(opts?.log, "log", false, strict);
}

/**
 * `serverName` is the SNI a client sends; a server has never read it (it
 * selects certificates by SNI through `sni`), so accepting it would declare a
 * field with no effect.
 */
export function assertServerTlsUpdateKeys(tls: ServerTlsUpdate): void {
	assertKnownKeys(tls, SERVER_TLS_UPDATE_KEYS);
	assertNoServerName(tls, "");
	assertKnownEntryKeys(tls.sni, SNI_ENTRY_KEYS, "sni");
	assertKnownEntryKeys(tls.sniUpsert, SNI_ENTRY_KEYS, "sniUpsert");
}

/**
 * Refuse unknown keys in `connect()` options. Not applied on the
 * `new WebTransport()` path, which ignores unknown keys as a W3C dictionary
 * does (docs/PARITY_MATRIX.md).
 */
export function assertClientOptionKeys(opts: ClientOptions | undefined): void {
	const strict = opts?.strictW3CErrors;
	assertKnownKeys(opts, CLIENT_OPTION_KEYS, undefined, strict);
	assertKnownKeys(opts?.tls, CLIENT_TLS_OPTION_KEYS, "tls", strict);
	assertKnownKeys(opts?.limits, LIMITS_OPTION_KEYS, "limits", strict);
	assertKnownEntryKeys(
		opts?.serverCertificateHashes,
		SERVER_CERTIFICATE_HASH_KEYS,
		"serverCertificateHashes",
		strict,
	);
}
