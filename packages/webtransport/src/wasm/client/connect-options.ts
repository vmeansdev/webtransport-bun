import { toUint8Array } from "../../shared/buffer-source.js";
import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
} from "../../shared/errors.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownEntryKeys,
	optionKeys,
} from "../../shared/options/options.js";
import {
	SERVER_CERTIFICATE_HASH_KEYS,
	validateServerCertificateHashEntries,
} from "../../shared/options/server-certificate-hashes.js";
import {
	createW3CMappedError,
	validateW3CClientOptions,
	type W3CClientOptionSurface,
	withW3CBrowserName,
} from "../../shared/options/w3c-client-options.js";
import type {
	ErrorCode,
	WebTransportCongestionControl,
} from "../../shared/types.js";
import type { LogEvent } from "../../shared/user-log.js";
import type { TicketStoreHost } from "../endpoint/endpoint.js";
import { normalizeEndpointOptions } from "../options.js";
import type {
	WasmEndpointOptions,
	WasmLimitsOptions,
	WasmNormalizedEndpointOptions,
} from "../options-defaults.js";
import { captureWasmConnectOptions } from "./capture-options.js";

export interface WasmConnectOptions {
	/**
	 * Comma-separated base64 SHA-256 cert hashes to pin (the `hashBase64` from
	 * `serveOverUdp`/`wt_generate_cert`) — the browser's
	 * `serverCertificateHashes` trust model. Without it or `caPem`, a
	 * `dev-insecure` test build accepts ANY server certificate and the shipped
	 * build refuses with `E_TLS`. When present it must be a non-empty string.
	 */
	certHashBase64?: string;
	/**
	 * PEM bundle of CA roots to verify the server's chain against, as an
	 * alternative to `certHashBase64` pinning. Mutually exclusive with it, and
	 * the only roots trusted — wasm has no system trust store. When present it
	 * must be a non-empty string.
	 */
	caPem?: string;
	limits?: WasmLimitsOptions;
	wtMaxSessions?: number;
	/** Opt-in QUIC TLS 1.3 early data (default false). */
	enable0Rtt?: boolean;
	/**
	 * Share the process-local 0-RTT ticket store across Wasm endpoints in this
	 * process (default false / per-endpoint). Same semantics as
	 * {@link WasmEndpointOptions.shareProcess0RttTicketStore}.
	 */
	shareProcess0RttTicketStore?: boolean;
	/**
	 * Opt-in dynamic QPACK table capacity (bytes). Default 0 (literal-only).
	 * Prefer {@link enableDynamicQpack} for the 4096/16 preset.
	 */
	qpackMaxTableCapacity?: number;
	/** SETTINGS_QPACK_BLOCKED_STREAMS; default 0, or 16 when capacity > 0 and omitted. */
	qpackBlockedStreams?: number;
	/** Alias for `{ qpackMaxTableCapacity: 4096, qpackBlockedStreams: 16 }`. */
	enableDynamicQpack?: boolean;
	/**
	 * Optional JS host for 0-RTT ticket hydrate/dump across fresh endpoints.
	 * Process-local opaque vault blobs only; durable IndexedDB is out of scope.
	 */
	ticketStore?: TicketStoreHost;
	/**
	 * W3C connect-time options, validated with the same checks as the native
	 * URL constructor and applied to this connection: `allowPooling` and
	 * `requireUnreliable` select the pooled endpoint, `congestionControl`
	 * configures it.
	 */
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	congestionControl?: WebTransportCongestionControl;
	/**
	 * W3C form of {@link certHashBase64}: the SHA-256 digests to pin, as
	 * `serverCertificateHashes(cert)` returns them. Mutually exclusive with
	 * `certHashBase64` and `caPem`, and with `allowPooling`
	 * (`NotSupportedError`, as in W3C).
	 */
	serverCertificateHashes?: W3CClientOptionSurface["serverCertificateHashes"];
	/**
	 * This connect's log events, the same events and text as native
	 * `connect()` reports (docs/SPEC.md, "Client log events"). Must be a
	 * function. Routed to this connect's session only, also when the endpoint
	 * is pooled, and never part of the pool key.
	 */
	log?: (event: LogEvent) => void;
	/** Detailed client log events; off by default (see {@link log}). */
	debug?: boolean;
	/** Options of the facade that wraps the session (`connectWasmUnified`). */
	strictW3CErrors?: boolean;
	datagramsReadableType?: "bytes" | "default";
}

export const WASM_CONNECT_OPTION_KEYS = optionKeys<WasmConnectOptions>()([
	"certHashBase64",
	"caPem",
	"limits",
	"wtMaxSessions",
	"enable0Rtt",
	"shareProcess0RttTicketStore",
	"qpackMaxTableCapacity",
	"qpackBlockedStreams",
	"enableDynamicQpack",
	"ticketStore",
	"allowPooling",
	"requireUnreliable",
	"congestionControl",
	"serverCertificateHashes",
	"strictW3CErrors",
	"datagramsReadableType",
	"log",
	"debug",
]);

/**
 * Only an omitted trust option means "no pin" / "no CA". A present one that
 * holds no pin or no PEM text would otherwise read as omitted and fall back
 * to the accept-any client of a dev build.
 */
function assertTrustText(
	value: unknown,
	key: "certHashBase64" | "caPem",
	strict: boolean | undefined,
): void {
	if (value === undefined) return;
	if (typeof value === "string" && value.trim().length > 0) return;
	throw createW3CMappedError(
		E_INVALID_ARGUMENT as ErrorCode,
		`E_INVALID_ARGUMENT: ${key} must be a non-empty string; omit it to pass no ${key === "caPem" ? "CA" : "pin"}`,
		strict,
	);
}

/**
 * A store is only ever called with `enable0Rtt`, and only through `take()` and
 * `put()`; anything else would be accepted here and then never used, or fail
 * later inside `manager.close()`.
 */
function assertTicketStore(
	store: unknown,
	enable0Rtt: boolean,
	strict: boolean | undefined,
): void {
	if (store === undefined) return;
	const methods = store as { take?: unknown; put?: unknown } | null;
	if (
		typeof store !== "object" ||
		typeof methods?.take !== "function" ||
		typeof methods.put !== "function"
	) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: ticketStore must be an object with take() and put() methods",
			strict,
		);
	}
	if (!enable0Rtt) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: ticketStore requires enable0Rtt: true",
			strict,
		);
	}
}

function bytesToBase64(bytes: Uint8Array): string {
	let binary = "";
	for (const byte of bytes) binary += String.fromCharCode(byte);
	return btoa(binary);
}

/**
 * Every check {@link connectWasm} makes before it dials, synchronously: the
 * endpoint options, the W3C connect-time options (with the native URL
 * constructor's messages and browser names), and the trust options. Returns
 * the normalized endpoint options and the pin to apply.
 *
 * @internal
 */
export function validateWasmConnectOptions(opts: WasmConnectOptions): {
	normalized: WasmNormalizedEndpointOptions;
	certHashBase64: string | undefined;
} {
	return validateCapturedOptions(
		captureWasmConnectOptions(opts, WASM_CONNECT_OPTION_KEYS),
	);
}

/** @internal */
export function validateCapturedOptions(opts: WasmConnectOptions) {
	// `log` and `debug` here are the client log, not the endpoint's ops log.
	const { log, debug, ...endpointOptions } = opts;
	let normalized: WasmNormalizedEndpointOptions;
	try {
		normalized = normalizeEndpointOptions(
			endpointOptions,
			WASM_CONNECT_OPTION_KEYS,
		);
	} catch (error) {
		// A client names its refusals as `strictW3CErrors` asks, as native does.
		throw withW3CBrowserName(error, opts.strictW3CErrors === true);
	}
	assertBooleanOption(opts.strictW3CErrors, "strictW3CErrors");
	const strict = opts.strictW3CErrors;
	assertFunctionOption(log, "log", false, strict);
	assertBooleanOption(debug, "debug", strict);
	validateW3CClientOptions(
		{
			allowPooling: opts.allowPooling,
			requireUnreliable: opts.requireUnreliable,
			congestionControl: opts.congestionControl,
			datagramsReadableType: opts.datagramsReadableType,
			serverCertificateHashes: opts.serverCertificateHashes,
		},
		strict,
	);
	assertTrustText(opts.certHashBase64, "certHashBase64", strict);
	assertTrustText(opts.caPem, "caPem", strict);
	assertTicketStore(opts.ticketStore, normalized.enable0Rtt === true, strict);
	let certHashBase64 = opts.certHashBase64;
	if (opts.serverCertificateHashes !== undefined) {
		assertKnownEntryKeys(
			opts.serverCertificateHashes,
			SERVER_CERTIFICATE_HASH_KEYS,
			"serverCertificateHashes",
			strict,
		);
		validateServerCertificateHashEntries(opts.serverCertificateHashes, strict);
		if (opts.certHashBase64 !== undefined || opts.caPem !== undefined) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: serverCertificateHashes and ${opts.certHashBase64 !== undefined ? "certHashBase64" : "caPem"} are mutually exclusive`,
				strict,
			);
		}
		certHashBase64 = opts.serverCertificateHashes
			.map((entry) => bytesToBase64(toUint8Array(entry.value)))
			.join(",");
	}
	const allowPooling = opts.allowPooling === true;
	// A `serverCertificateHashes` pin with pooling was refused above.
	if (allowPooling && opts.certHashBase64 !== undefined) {
		throw createW3CMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: certHashBase64 cannot be used with allowPooling=true",
			true,
		);
	}
	if (allowPooling && normalized.enable0Rtt === true) {
		throw createW3CMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
			strict,
		);
	}
	if (certHashBase64 !== undefined && opts.caPem !== undefined) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: certHashBase64 and caPem are mutually exclusive",
			strict,
		);
	}
	return { normalized, certHashBase64 };
}
