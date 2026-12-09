import {
	assertCertGenerationOptions,
	WASM_ENDPOINT_OPTION_KEYS,
} from "../api.js";
import { bindPortError } from "../../shared/bind-host.js";
import {
	E_INVALID_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "../../shared/errors.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownEntryKeys,
	assertKnownKeys,
	assertRequiredContainer,
	optionKeys,
} from "../../shared/options/options.js";
import {
	assertCertPairArgument,
	assertNoServerCaPem,
	assertNoServerName,
	assertPemArgument,
	assertSniEntriesArgument,
	assertSniEntryArgument,
	assertTlsArgumentObject,
	assertTlsUpdateArgument,
	validateUnknownSniPolicy,
} from "../../shared/options/server-tls-args.js";
import type {
	WasmCreateServerOptions,
	WasmCreateServerTls,
	WasmSniEntry,
	WasmWebTransportServer,
} from "../create-server-loader.js";

export const WASM_SNI_ENTRY_KEYS = optionKeys<WasmSniEntry>()([
	"serverName",
	"certPem",
	"keyPem",
]);
export const WASM_CREATE_SERVER_TLS_KEYS = optionKeys<WasmCreateServerTls>()([
	"certPem",
	"keyPem",
	"allowSelfSigned",
	"commonName",
	"validityDays",
	"sni",
	"unknownSniPolicy",
]);
export const WASM_CREATE_SERVER_OPTION_KEYS =
	optionKeys<WasmCreateServerOptions>()([
		"host",
		"port",
		"tls",
		"onSession",
		"wasm",
		"bind",
		...WASM_ENDPOINT_OPTION_KEYS,
	]);
export const WASM_TLS_UPDATE_KEYS = optionKeys<
	Parameters<WasmWebTransportServer["updateTls"]>[0]
>()(["certPem", "keyPem", "sni", "sniUpsert", "sniRemove", "unknownSniPolicy"]);
// `caPem` and `serverName` are no server option, but they stay known keys so
// that passing one gets native's E_UNSUPPORTED_ARGUMENT, not "unknown option".
export const SERVER_ONLY_REFUSED_KEYS = ["caPem", "serverName"] as const;
export const WASM_CERT_UPDATE_KEYS = optionKeys<
	Parameters<WasmWebTransportServer["updateCert"]>[0]
>()(["certPem", "keyPem"]);

/** Refuse a `createServer` option bag the wasm server cannot honour. */
export function assertCreateServerOptions(opts: WasmCreateServerOptions): void {
	assertRequiredContainer(opts);
	assertRequiredContainer(opts.tls, "tls");
	assertKnownKeys(opts, WASM_CREATE_SERVER_OPTION_KEYS);
	assertNoServerName(opts.tls, "tls.");
	assertNoServerCaPem(opts.tls, "tls.");
	assertKnownKeys(
		opts.tls,
		[...WASM_CREATE_SERVER_TLS_KEYS, ...SERVER_ONLY_REFUSED_KEYS],
		"tls",
	);
	assertKnownEntryKeys(opts.tls?.sni, WASM_SNI_ENTRY_KEYS, "tls.sni");
	assertPemArgument(opts.tls?.certPem, "tls.certPem");
	assertPemArgument(opts.tls?.keyPem, "tls.keyPem");
	assertSniEntriesArgument(opts.tls?.sni, "tls.sni");
	validateUnknownSniPolicy(opts.tls?.unknownSniPolicy);
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.debug, "debug");
	assertFunctionOption(opts.onSession, "onSession", true);
	assertFunctionOption(opts.log, "log", false);
	assertCertGenerationOptions(
		opts.tls?.commonName,
		opts.tls?.validityDays,
		"tls.",
	);
	const portError = bindPortError(opts.port);
	if (portError !== undefined) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${portError}`,
		);
	}
}

export function assertCertUpdateArgument(
	tls: Parameters<WasmWebTransportServer["updateCert"]>[0],
): void {
	assertTlsArgumentObject(tls, "tls");
	assertKnownKeys(tls, WASM_CERT_UPDATE_KEYS);
	assertCertPairArgument(tls);
}

export function assertWasmTlsUpdate(
	tls: Parameters<WasmWebTransportServer["updateTls"]>[0],
): void {
	assertTlsArgumentObject(tls, "tls");
	assertNoServerName(tls, "");
	assertNoServerCaPem(tls, "");
	assertKnownKeys(tls, [...WASM_TLS_UPDATE_KEYS, ...SERVER_ONLY_REFUSED_KEYS]);
	assertKnownEntryKeys(tls.sni, WASM_SNI_ENTRY_KEYS, "sni");
	assertKnownEntryKeys(tls.sniUpsert, WASM_SNI_ENTRY_KEYS, "sniUpsert");
	assertTlsUpdateArgument(tls);
}

export function assertSniUpsertArgument(entry: WasmSniEntry): void {
	assertTlsArgumentObject(entry, "entry");
	assertKnownKeys(entry, WASM_SNI_ENTRY_KEYS);
	assertSniEntryArgument(entry, "entry");
}
