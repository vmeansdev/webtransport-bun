import { type WasmModule, wasmTlsRefusalCode } from "../backend-wasm.js";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../errors.js";
import type { ErrorCode } from "../types.js";
import type { UdpTransport } from "../wasm-relay.js";
import { WasmTransportManager } from "./manager.js";
import { normalizeWasmEndpointOptions } from "./options.js";
import type { WasmEndpointOptions } from "./options-defaults.js";
import type { WasmSession } from "./session.js";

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
	opts: {
		localAddress?: string;
		localPort: number;
		commonName?: string;
		validityDays?: number;
		/** Optional PEM pair — when both set, the endpoint is built atomically (no generate-then-rotate). */
		certPem?: string;
		keyPem?: string;
		onSession: (session: WasmSession) => void;
	} & WasmEndpointOptions,
): Promise<{
	manager: WasmTransportManager;
	certHashBase64: string;
	localPort: number;
}> {
	assertNoServerTicketStore(opts);
	const normalized = normalizeWasmEndpointOptions(opts);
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
		const pemFields =
			opts.certPem != null && opts.keyPem != null
				? { certPem: opts.certPem, keyPem: opts.keyPem }
				: {};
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

/**
 * Connect over the wasm backend and present the session through the shared
 * {@link WebTransportLike} contract. The returned `transport` is backend
 * agnostic; `manager` is exposed so callers can `close()` the endpoint.
 */
