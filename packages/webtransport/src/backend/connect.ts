import type { TicketStoreHost, WasmModule } from "../backend-wasm.js";
import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../errors.js";
import type { ErrorCode, WasmRateLimitOptions } from "../types.js";
import {
	wasmCaFingerprint,
	wasmPoolKey,
	wasmPoolMakeRoom,
	wasmPoolPut,
	wasmPoolRelease,
	wasmPoolTake,
} from "../wasm-endpoint-pool.js";
import type { UdpTransport } from "../wasm-relay.js";
import { WasmTransportManager } from "./manager.js";
import { normalizeWasmEndpointOptions } from "./options.js";
import type {
	WasmEndpointOptions,
	WasmLimitsOptions,
	WasmNormalizedEndpointOptions,
} from "./options-defaults.js";
import { awaitClientReady } from "./reservations.js";
import type { WasmSession } from "./session.js";

export interface WasmConnectOptions {
	/**
	 * Comma-separated base64 SHA-256 cert hashes to pin (the `hashBase64` from
	 * `serveOverUdp`/`wt_generate_cert`) — the browser's
	 * `serverCertificateHashes` trust model. STRONGLY recommended: without it
	 * the client accepts ANY server certificate.
	 */
	certHashBase64?: string;
	/**
	 * PEM bundle of CA roots to verify the server's chain against, as an
	 * alternative to `certHashBase64` pinning. Mutually exclusive with it, and
	 * the only roots trusted — wasm has no system trust store.
	 */
	caPem?: string;
	limits?: WasmLimitsOptions;
	rateLimits?: WasmRateLimitOptions;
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
	/** W3C facade options applied when wrapping the session as WasmWebTransport. */
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	congestionControl?: "default" | "throughput" | "low-latency";
	strictW3CErrors?: boolean;
	datagramsReadableType?: "bytes" | "default";
}

function acquirePooledManager(args: {
	createManager: () => WasmTransportManager;
	udp: UdpTransport;
	authority: string;
	addr: string;
	peerAddr: string;
	opts: WasmConnectOptions;
	normalized: WasmNormalizedEndpointOptions;
	caFingerprint: string | undefined;
}): { mgr: WasmTransportManager; lease: () => void } {
	const {
		createManager,
		udp,
		authority,
		addr,
		peerAddr,
		opts,
		normalized,
		caFingerprint,
	} = args;
	let mgr: WasmTransportManager;
	const url = (() => {
		try {
			return new URL(
				authority.includes("://") ? authority : `https://${authority}`,
			);
		} catch {
			return null;
		}
	})();
	const host = url?.hostname ?? authority;
	const port = url?.port
		? Number(url.port)
		: peerAddr.includes(":")
			? Number(peerAddr.slice(peerAddr.lastIndexOf(":") + 1))
			: 443;
	const key = wasmPoolKey({
		scheme: url?.protocol?.replace(":", "") || "https",
		host,
		port,
		serverName: host,
		requireUnreliable: opts.requireUnreliable,
		congestionControl: opts.congestionControl,
		tlsFingerprint: opts.certHashBase64
			? `cert:${opts.certHashBase64}`
			: caFingerprint
				? `ca:${caFingerprint}`
				: "accept-any",
		peerAddr,
		addr,
		limits: normalized.limits,
		rateLimits: normalized.rateLimits,
		wtMaxSessions: normalized.wtMaxSessions,
		qpackMaxTableCapacity: normalized.qpackMaxTableCapacity,
		qpackBlockedStreams: normalized.qpackBlockedStreams,
		enable0Rtt: normalized.enable0Rtt,
		shareProcess0RttTicketStore: normalized.shareProcess0RttTicketStore,
		ticketStore: opts.ticketStore,
	});
	const hit = wasmPoolTake(key);
	if (hit) {
		mgr = hit;
		// The pooled endpoint keeps its own socket; this one will never be used.
		try {
			udp.close?.();
		} catch {}
	} else {
		try {
			wasmPoolMakeRoom();
		} catch (error) {
			try {
				udp.close?.();
			} catch {}
			throw error;
		}
		mgr = createManager();
		wasmPoolPut(key, mgr);
	}
	const pooledMgr = mgr;
	let leased = true;
	const lease = () => {
		if (!leased) return;
		leased = false;
		wasmPoolRelease(pooledMgr);
	};
	return { mgr, lease };
}

/**
 * Client: connect to a WebTransport server over the given UDP transport.
 *
 * Ownership: once the options have been validated, `udp` belongs to the
 * library. The manager returned for a new endpoint closes it when the manager
 * closes; on a pool hit (`allowPooling`) the pooled manager keeps using the
 * transport it was created with and the unused `udp` passed here is closed
 * before this returns. Option validation errors are thrown before ownership
 * moves, so the caller still owns `udp` then.
 *
 * A manager that is not pooled closes itself (and releases `udp`) once its
 * QUIC connection has ended, which the engine does one handshake timeout after
 * the last session closes; it is a single-connection manager. A pooled manager
 * stays in the pool until it is closed or evicted.
 *
 * With `allowPooling`, every option that shapes the endpoint takes part in the
 * pool key (see `wasmPoolKey`); `enable0Rtt` cannot be combined with pooling.
 */
export async function connectWasm(
	wasm: WasmModule,
	udp: UdpTransport,
	authority: string,
	addr = "127.0.0.1:0",
	peerAddr = "127.0.0.1:443",
	opts: WasmConnectOptions = {},
): Promise<{ session: WasmSession; manager: WasmTransportManager }> {
	const normalized = normalizeWasmEndpointOptions(opts);
	const allowPooling = opts.allowPooling === true;
	if (allowPooling && opts.certHashBase64) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: serverCertificateHashes cannot be used with allowPooling=true",
		);
	}
	if (allowPooling && normalized.enable0Rtt === true) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
		);
	}
	if (opts.certHashBase64 && opts.caPem) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: certHashBase64 and caPem are mutually exclusive",
		);
	}

	const createManager = (): WasmTransportManager => {
		try {
			const created = WasmTransportManager.create(
				wasm,
				udp,
				false,
				addr,
				peerAddr,
				null,
				normalized,
				opts.certHashBase64,
				opts.ticketStore ?? null,
				opts.caPem,
			);
			created.ownTransport(udp);
			return created;
		} catch (error) {
			try {
				udp.close?.();
			} catch {}
			throw error;
		}
	};

	let mgr: WasmTransportManager;
	let lease: (() => void) | null = null;
	if (allowPooling) {
		const caFingerprint = opts.caPem
			? await wasmCaFingerprint(opts.caPem)
			: undefined;
		({ mgr, lease } = acquirePooledManager({
			createManager,
			udp,
			authority,
			addr,
			peerAddr,
			opts,
			normalized,
			caFingerprint,
		}));
	} else {
		mgr = createManager();
		mgr._releaseWhenIdle();
	}

	try {
		mgr.rememberAuthority(authority);
		await mgr.hydrateTicketsFromHost(authority);
		const session = mgr.connectClient(authority);
		await awaitClientReady(session, mgr, opts.strictW3CErrors);
		if (lease) session.closed.then(lease, lease);
		return { session, manager: mgr };
	} catch (err) {
		if (lease) lease();
		else {
			try {
				void mgr.close().catch(() => {});
			} catch {}
		}
		throw err;
	}
}
