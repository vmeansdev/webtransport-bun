import type { WasmModule } from "../endpoint/endpoint.js";
import { WasmTransportManager } from "../manager/manager.js";
import { awaitClientReady, sessionKey } from "../manager/reservations.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";
import type { WasmSession } from "../session/session.js";
import { closeUdpTransport } from "../transport/udp-close.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import { captureWasmConnectOptions } from "./capture-options.js";
import { bindSessionLog, connectTarget, WasmClientLog } from "./client-log.js";
import {
	validateCapturedOptions,
	WASM_CONNECT_OPTION_KEYS,
	type WasmConnectOptions,
} from "./connect-options.js";
import { assertConnectTarget } from "./connect-target.js";
import {
	wasmCaFingerprint,
	wasmPoolKey,
	wasmPoolMakeRoom,
	wasmPoolPut,
	wasmPoolRelease,
	wasmPoolTake,
} from "./wasm-endpoint-pool.js";

export type { WasmConnectOptions } from "./connect-options.js";

function acquirePooledManager(args: {
	createManager: () => WasmTransportManager;
	authority: string;
	addr: string;
	peerAddr: string;
	opts: WasmConnectOptions;
	normalized: WasmNormalizedEndpointOptions;
	caFingerprint: string | undefined;
}): { mgr: WasmTransportManager; lease: () => void } {
	const {
		createManager,
		authority,
		addr,
		peerAddr,
		opts,
		normalized,
		caFingerprint,
	} = args;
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
			caFingerprint !== undefined ? `ca:${caFingerprint}` : "accept-any",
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
	let mgr = wasmPoolTake(key);
	if (!mgr) {
		wasmPoolMakeRoom();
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
	opts = captureWasmConnectOptions(opts, WASM_CONNECT_OPTION_KEYS);
	const { normalized, certHashBase64 } = validateCapturedOptions(opts);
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

	let udpNeedsClose = true;
	const createManager = (): WasmTransportManager => {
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
		udpNeedsClose = false;
		return created;
	};

	let mgr: WasmTransportManager | undefined;
	let lease: (() => void) | null = null;
	try {
		if (allowPooling) {
			const caFingerprint =
				opts.caPem !== undefined
					? await wasmCaFingerprint(opts.caPem)
					: undefined;
			({ mgr, lease } = acquirePooledManager({
				createManager,
				authority,
				addr,
				peerAddr,
				opts,
				normalized,
				caFingerprint,
			}));
			if (udpNeedsClose) {
				// A pool hit keeps its own socket. Release this one before dialing.
				udpNeedsClose = false;
				await closeUdpTransport(udp);
			}
		} else {
			mgr = createManager();
			mgr._releaseWhenIdle();
		}
		mgr.rememberAuthority(authority);
		await mgr.hydrateTicketsFromHost(authority);
		const session = mgr.connectClient(authority);
		await awaitClientReady(session, mgr, opts.strictW3CErrors);
		if (lease) session.closed.then(lease, lease);
		return { session, manager: mgr };
	} catch (err) {
		if (udpNeedsClose) await closeUdpTransport(udp).catch(() => {});
		if (lease) lease();
		else await mgr?.close().catch(() => {});
		throw err;
	}
}
