import { type WasmModule, wasmTlsRefusalCode } from "../endpoint/endpoint.js";
import { bindPortError, normalizeBindHost } from "../../shared/bind-host.js";
import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../shared/errors.js";
import {
	assertFunctionOption,
	assertOptionsContainer,
	optionKeys,
} from "../../shared/options/options.js";
import {
	assertPemArgument,
	assertPemPairComplete,
	decodePem,
} from "../../shared/options/server-tls-args.js";
import type { ErrorCode } from "../../shared/types.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import { WasmTransportManager } from "../manager/manager.js";
import {
	normalizeEndpointOptions,
	normalizeWasmEndpointOptions,
} from "../options.js";
import type { WasmEndpointOptions } from "../options-defaults.js";
import {
	invalidOption,
	WASM_ENDPOINT_OPTION_KEYS,
} from "../options-defaults.js";
import type { WasmSession } from "../session/session.js";

/**
 * `ticketStore` hydrates and persists CLIENT tickets for 0-RTT resumption. The
 * wasm server keeps its ticket-encryption state inside the engine and has no
 * host-side store to feed, so the option would do nothing; refuse it rather
 * than ignore it.
 */
function assertNoServerTicketStore(opts: WasmEndpointOptions): void {
	if (opts.ticketStore !== undefined) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: ticketStore is a client option (0-RTT ticket hydrate/persist); the wasm server does not take one",
		);
	}
}

/** Server: accept WebTransport sessions over the given UDP transport. */
export function createWasmServer(
	wasm: WasmModule,
	udp: UdpTransport,
	onSession: (session: WasmSession) => void,
	addr = "0.0.0.0:443",
	peerAddr = "127.0.0.1:0",
	opts: WasmEndpointOptions = {},
): WasmTransportManager {
	assertFunctionOption(onSession, "onSession", true);
	assertOptionsContainer(opts);
	assertNoServerTicketStore(opts);
	const normalized = normalizeWasmEndpointOptions(opts);
	const mgr = WasmTransportManager.create(
		wasm,
		udp,
		true,
		addr,
		peerAddr,
		onSession,
		normalized,
	);
	if (opts.log) mgr.setLog(opts.log, opts.debug === true);
	return mgr;
}

type ServeOverUdpOptions = {
	localAddress?: string;
	localPort: number;
	commonName?: string;
	validityDays?: number;
	/** Optional PEM pair — when both set, the endpoint is built atomically (no generate-then-rotate). */
	certPem?: string;
	keyPem?: string;
	onSession: (session: WasmSession) => void;
} & WasmEndpointOptions;

/**
 * The PEM pair to build the endpoint with, or none to generate a certificate.
 * As `createServer`: both halves or neither (an empty string is omitted).
 */
function serveOverUdpPemPair(
	certPem: unknown,
	keyPem: unknown,
): { certPem: string; keyPem: string } | Record<string, never> {
	assertPemArgument(certPem, "certPem");
	assertPemArgument(keyPem, "keyPem");
	return assertPemPairComplete(certPem, keyPem)
		? { certPem: decodePem(certPem), keyPem: decodePem(keyPem) }
		: {};
}

const SERVE_OVER_UDP_OPTION_KEYS = optionKeys<ServeOverUdpOptions>()([
	"localAddress",
	"localPort",
	"commonName",
	"validityDays",
	"certPem",
	"keyPem",
	"onSession",
	...WASM_ENDPOINT_OPTION_KEYS,
]);

/**
 * @internal Refuse a generated-certificate `commonName` that is not a
 * non-empty string or a `validityDays` outside the integer range `1..14` the
 * engine would otherwise clamp into (browsers accept a hash-pinned
 * certificate for at most 14 days). `prefix` is the path the caller's options
 * put them under, such as `"tls."`.
 */
export function assertCertGenerationOptions(
	commonName: unknown,
	validityDays: unknown,
	prefix = "",
): void {
	if (
		commonName !== undefined &&
		(typeof commonName !== "string" || commonName.length === 0)
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${prefix}commonName must be a non-empty string`,
		);
	}
	if (
		validityDays !== undefined &&
		(!Number.isInteger(validityDays) ||
			(validityDays as number) < 1 ||
			(validityDays as number) > 14)
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${prefix}validityDays must be an integer in 1..14, got ${JSON.stringify(validityDays)}`,
		);
	}
}

/**
 * Browser/IWA convenience: serve WebTransport over a Direct Sockets UDPSocket.
 * Returns the manager and the `serverCertificateHashes` value clients must pin.
 * `bind` is `(localAddress, localPort) => Promise<UdpTransport>` — pass
 * `DirectSocketsUdpTransport.bind` (kept injectable so the package core has no
 * hard dependency on the browser-only module).
 */
export async function serveOverUdp(
	wasm: WasmModule,
	bind: (localAddress: string, localPort: number) => Promise<UdpTransport>,
	opts: ServeOverUdpOptions,
): Promise<{
	manager: WasmTransportManager;
	certHashBase64: string;
	localPort: number;
}> {
	assertNoServerTicketStore(opts);
	const normalized = normalizeEndpointOptions(opts, SERVE_OVER_UDP_OPTION_KEYS);
	assertFunctionOption(opts.onSession, "onSession", true);
	assertCertGenerationOptions(opts.commonName, opts.validityDays);
	const pemFields = serveOverUdpPemPair(opts.certPem, opts.keyPem);
	const portError = bindPortError(opts.localPort, "localPort");
	if (portError !== undefined) throw invalidOption(portError);
	if (opts.localAddress !== undefined) {
		const host = normalizeBindHost(opts.localAddress, "localAddress");
		if ("error" in host) throw invalidOption(host.error);
	}
	const udp = await bind(opts.localAddress ?? "0.0.0.0", opts.localPort);
	// With the ephemeral port 0 the OS picks; the endpoint must be told the real
	// port or it advertises :0 as its own address.
	const localPort = udp.localPort ?? opts.localPort;
	let adopted = false;
	let eid: number | null = null;
	try {
		if (opts.localPort === 0 && localPort === 0) {
			throw new Error(
				"bind() requested ephemeral port 0 but the transport did not report a bound localPort",
			);
		}
		const notBefore = Math.floor(Date.now() / 1000) - 3600;
		const json = wasm.wt_new_server_with_options(
			JSON.stringify({
				addr: `${opts.localAddress ?? "0.0.0.0"}:${localPort}`,
				peerAddr: "127.0.0.1:0",
				commonName: opts.commonName ?? "localhost",
				validityDays: opts.validityDays ?? 14,
				notBeforeUnix: notBefore,
				...pemFields,
				...normalized,
			}),
		);
		let parsed: { eid?: number; hashBase64?: string; error?: string };
		try {
			parsed = JSON.parse(json) as {
				eid?: number;
				hashBase64?: string;
				error?: string;
			};
		} catch (cause) {
			throw new Error("wt_new_server returned invalid JSON", { cause });
		}
		if (parsed.error || parsed.eid == null || parsed.hashBase64 == null) {
			const refusalCode = wasmTlsRefusalCode(parsed.error ?? "");
			if (refusalCode !== undefined) {
				throw new WebTransportError(refusalCode, parsed.error as string);
			}
			throw new Error(`wt_new_server failed: ${parsed.error ?? "unknown"}`);
		}
		// From here the wasm side owns an endpoint. Until `adopted`, nothing
		// else will ever free it, so the catch below has to.
		eid = parsed.eid;
		const manager = WasmTransportManager.adopt(
			wasm,
			udp,
			parsed.eid,
			opts.onSession,
			normalized,
		);
		// manager.close() now releases the bound UDP socket too.
		manager.ownTransport(udp);
		adopted = true;
		if (opts.log) manager.setLog(opts.log, opts.debug === true);
		return { manager, certHashBase64: parsed.hashBase64, localPort };
	} catch (err) {
		if (!adopted) {
			// Once adopted, manager.close() owns both of these.
			if (eid != null) {
				try {
					wasm.wt_close_endpoint(eid);
				} catch {
					/* ignore close failures during cleanup */
				}
			}
			try {
				udp.close?.();
			} catch {
				/* ignore close failures during cleanup */
			}
		}
		throw err;
	}
}
