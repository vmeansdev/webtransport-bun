import type { WasmModule } from "../endpoint/endpoint.js";
import {
	wasmCaFingerprint,
	wasmPoolKey,
	wasmPoolMakeRoom,
	wasmPoolPut,
	wasmPoolRelease,
	wasmPoolTake,
} from "./wasm-endpoint-pool.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import { bindSessionLog, connectTarget, WasmClientLog } from "./client-log.js";
import {
	validateWasmConnectOptions,
	type WasmConnectOptions,
} from "./connect-options.js";
import { assertConnectTarget } from "./connect-target.js";
import { WasmTransportManager } from "../manager/manager.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";
import { awaitClientReady, sessionKey } from "../manager/reservations.js";
import type { WasmSession } from "../session/session.js";

export type { WasmConnectOptions } from "./connect-options.js";

function acquirePooledManager(args: {
	createManager: () => WasmTransportManager;
	udp: UdpTransport;
	authority: string;
	addr: string;
	peerAddr: string;
	opts: WasmConnectOptions;
	normalized: WasmNormalizedEndpointOptions;
	certHashBase64: string | undefined;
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
		certHashBase64,
		caFingerprint,
	} = args;
	let mgr: WasmTransportManager;
	// `assertConnectTarget` has checked both: a host[:port] and a socket address.
	const url = new URL(`https://${authority}`);
	const host = url.hostname;
	const port = url.port
		? Number(url.port)
		: Number(peerAddr.slice(peerAddr.lastIndexOf(":") + 1));
	const key = wasmPoolKey({
		scheme: "https",
		host,
		port,
		serverName: host,
		requireUnreliable: opts.requireUnreliable,
		congestionControl: opts.congestionControl,
		tlsFingerprint:
			certHashBase64 !== undefined
				? `cert:${certHashBase64}`
				: caFingerprint !== undefined
					? `ca:${caFingerprint}`
					: "accept-any",
		peerAddr,
		addr,
		limits: normalized.limits,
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
	const { normalized, certHashBase64 } = validateWasmConnectOptions(opts);
	assertConnectTarget(authority, addr, peerAddr, opts.strictW3CErrors);
	const logger = opts.log
		? new WasmClientLog(
				opts.log,
				opts.debug === true,
				connectTarget(authority, peerAddr),
			)
		: null;
	try {
		const connected = await dial(
			wasm,
			udp,
			authority,
			addr,
			peerAddr,
			opts,
			normalized,
			certHashBase64,
		);
		if (logger) {
			const { session } = connected;
			bindSessionLog(
				session,
				logger.forSession(session, sessionKey(session.conn, session.sessionId)),
			);
		}
		return connected;
	} catch (error) {
		logger?.connectFailed(error);
		throw error;
	}
}

async function dial(
	wasm: WasmModule,
	udp: UdpTransport,
	authority: string,
	addr: string,
	peerAddr: string,
	opts: WasmConnectOptions,
	normalized: WasmNormalizedEndpointOptions,
	certHashBase64: string | undefined,
): Promise<{ session: WasmSession; manager: WasmTransportManager }> {
	const allowPooling = opts.allowPooling === true;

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
				certHashBase64,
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
		const caFingerprint =
			opts.caPem !== undefined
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
			certHashBase64,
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
