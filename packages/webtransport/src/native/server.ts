import {
	decodeMirrorReports,
	normalizeMirrorReportsMax,
	sendDatagramMirrorChecked,
} from "../datagram-mirror.js";
import {
	createServerCloseContract,
	SERVER_CLOSING_CLOSE_CODE,
	SERVER_CLOSING_CLOSE_REASON,
} from "../server-close.js";
import { withoutInternalMetrics } from "../server-internals.js";
import type { CloseInfo } from "../types.js";
import { getNativeOrThrow } from "./addon.js";
import type { NativeServerSessionEvent } from "./addon-types.js";
import { toWebTransportError, warnIfLeakyBunRuntime } from "./error-helpers.js";
import {
	buildServerConfig,
	decodePem,
	decodeSniEntries,
	tlsUpdateToJson,
} from "./server-config.js";
import {
	bindServerInternals,
	createServerLogHelpers,
	sendServerMirrorPaced,
} from "./server-internals-binding.js";
import { NativeServerSession } from "./server-session.js";
import type { WebTransportServer } from "./types-server.js";
import type { ServerOptions } from "./types-server-options.js";
import { validateUnknownSniPolicy } from "./validate-limits.js";

/**
 * Create an in-process WebTransport server.
 *
 * Validates options, binds a UDP socket on the specified port (or ephemeral port 0),
 * and calls `opts.onSession` for each incoming client session.
 *
 * @param opts - Server configuration. Requires `port`, `tls` (certPem, keyPem), and `onSession` callback.
 * A `certPem` without a `keyPem` (or the reverse) is `E_INVALID_ARGUMENT`; the SNI map holds at most 1024 entries (`E_LIMIT_EXCEEDED`).
 * @returns WebTransportServer with address, live TLS management methods, `close()`, and `metricsSnapshot()`.
 * @throws Error if native addon is not loaded.
 * @throws WebTransportError with a stable `code` for every other failure:
 *   `E_INVALID_ARGUMENT` (malformed options, including a missing or
 *   out-of-range `port`, an invalid or duplicate SNI `serverName`, a bad
 *   `unknownSniPolicy`, SNI management without an explicit default
 *   certificate), `E_UNSUPPORTED_ARGUMENT` (e.g. server `tls.caPem`), `E_TLS`
 *   (the certificate/key material itself is missing, unparseable or
 *   mismatched) or `E_INTERNAL` (the server could not start, e.g. the port is
 *   in use). The TLS methods reject the same way.
 *
 * @example
 * ```ts
 * const server = createServer({
 *   port: 4433,
 *   tls: { certPem: "...", keyPem: "..." },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * // server.address.port
 * await server.close();
 * ```
 */
export function createServer(opts: ServerOptions): WebTransportServer {
	warnIfLeakyBunRuntime();
	const native = getNativeOrThrow();
	const cfg = buildServerConfig(opts);
	const closedResolvers = new Map<string, (info: CloseInfo) => void>();
	let activeOnSessionCallbacks = 0;
	let onSessionDrainResolve: (() => void) | null = null;

	const { emitUserLog, logCallback } = createServerLogHelpers(opts.log);

	// Set the moment close() starts (before the native close), so a session
	// event that is already queued in the TSFN batcher cannot reach user code.
	let closing = false;
	const closeLateAcceptedSession = (
		id: string,
		peerIp: string,
		peerPort: number,
	): void => {
		try {
			new native.SessionHandle(id, peerIp, peerPort).close(
				SERVER_CLOSING_CLOSE_CODE,
				SERVER_CLOSING_CLOSE_REASON,
			);
		} catch {
			// The native close already tore this session down; nothing is
			// owed to anyone.
		}
	};
	const onSessionEvents = (events: NativeServerSessionEvent[]): void => {
		for (const evt of events) {
			if (
				evt.name === "session" &&
				evt.id != null &&
				evt.peerIp != null &&
				evt.peerPort != null
			) {
				if (closing) {
					// Accepted natively but delivered after close() began: the
					// TSFN batcher can flush an accept queued before the close.
					// It must not reach onSession (no callback after close) and
					// must not register a `closed` resolver the close sweep has
					// already run past. Close it on the wire with the same pair
					// every other session of a closing server gets.
					closeLateAcceptedSession(evt.id, evt.peerIp, evt.peerPort);
					continue;
				}
				let closedResolve!: (info: CloseInfo) => void;
				const closedPromise = new Promise<CloseInfo>((resolve) => {
					closedResolve = resolve;
				});
				closedResolvers.set(evt.id, closedResolve);
				const nativeSession = new native.SessionHandle(
					evt.id,
					evt.peerIp,
					evt.peerPort,
				);
				const session = new NativeServerSession(
					nativeSession,
					closedPromise,
					cfg.mergedLimits.backpressureTimeoutMs,
				);
				activeOnSessionCallbacks++;
				let maybePromise: void | Promise<void>;
				try {
					maybePromise = opts.onSession(session);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					session.close({
						code: 0,
						reason: `onSession callback threw: ${msg}`,
					});
					emitUserLog({
						level: "error",
						msg: `E_INVALID_ARGUMENT: onSession callback threw: ${msg}`,
						sessionId: evt.id,
						peerIp: evt.peerIp,
						peerPort: evt.peerPort,
					});
					onSessionCallbackDone();
					continue;
				}
				if (maybePromise && typeof maybePromise.then === "function") {
					maybePromise.then(onSessionCallbackDone, (err) => {
						const msg = err instanceof Error ? err.message : String(err);
						session.close({
							code: 0,
							reason: `onSession callback rejected: ${msg}`,
						});
						emitUserLog({
							level: "error",
							msg: `E_INVALID_ARGUMENT: onSession callback rejected: ${msg}`,
							sessionId: evt.id,
							peerIp: evt.peerIp,
							peerPort: evt.peerPort,
						});
						onSessionCallbackDone();
					});
				} else {
					onSessionCallbackDone();
				}
			} else if (evt.name === "session_closed" && evt.id != null) {
				const resolve = closedResolvers.get(evt.id);
				closedResolvers.delete(evt.id);
				if (resolve) resolve({ code: evt.code, reason: evt.reason });
			}
		}
	};

	let handle: InstanceType<typeof native.ServerHandle>;
	try {
		handle = new native.ServerHandle(
			opts.port,
			cfg.bindHost,
			opts.debug === true,
			cfg.tlsJson,
			cfg.limitsJson,
			cfg.rateLimitsJson,
			cfg.serverOptsJson,
			onSessionEvents,
			logCallback,
		);
	} catch (err) {
		throw toWebTransportError(err);
	}
	// Native rejects with a plain Error whose message carries the code; the
	// public contract is a WebTransportError with `code` set.
	const mapNative = async <T>(op: () => Promise<T>): Promise<T> => {
		try {
			return await op();
		} catch (err) {
			throw toWebTransportError(err);
		}
	};

	function onSessionCallbackDone() {
		activeOnSessionCallbacks--;
		if (activeOnSessionCallbacks <= 0 && onSessionDrainResolve) {
			onSessionDrainResolve();
			onSessionDrainResolve = null;
		}
	}

	const server: WebTransportServer = {
		address: { host: cfg.bindHost, port: handle.port },
		congestionControl: opts.congestionControl ?? "default",
		updateCert: (tls) =>
			mapNative(() =>
				handle.updateCert(decodePem(tls.certPem), decodePem(tls.keyPem)),
			),
		updateTls: (tls) =>
			mapNative(async () => {
				validateUnknownSniPolicy(tls.unknownSniPolicy);
				await handle.updateTls(tlsUpdateToJson(tls));
			}),
		replaceSniCerts: (sni) =>
			mapNative(() =>
				handle.replaceSniCerts(JSON.stringify(decodeSniEntries(sni))),
			),
		upsertSniCert: (entry) =>
			mapNative(() =>
				handle.upsertSniCert(
					entry.serverName,
					decodePem(entry.certPem),
					decodePem(entry.keyPem),
				),
			),
		removeSniCert: (serverName) =>
			mapNative(() => handle.removeSniCert(serverName)),
		setUnknownSniPolicy: (policy) =>
			mapNative(async () => {
				validateUnknownSniPolicy(policy, true);
				await handle.setUnknownSniPolicy(policy);
			}),
		tlsSnapshot: () => {
			try {
				return handle.tlsSnapshot();
			} catch (err) {
				throw toWebTransportError(err);
			}
		},
		sendDatagramMirror: (targets, payload) =>
			sendDatagramMirrorChecked(
				(ids, bytes) => handle.sendDatagramMirror(ids, bytes),
				targets,
				payload,
			),
		sendDatagramMirrorPaced: (targets, payload) =>
			sendServerMirrorPaced(handle, targets, payload),
		readMirrorReports: (max) => {
			const bounded = normalizeMirrorReportsMax(max);
			if (bounded === 0) return decodeMirrorReports([]);
			return decodeMirrorReports(handle.readMirrorReports?.(bounded) ?? []);
		},
		close: createServerCloseContract({
			closeNative: () => {
				closing = true;
				return handle.close();
			},
			resolveOwnedSessions: (info) => {
				for (const [id, resolve] of closedResolvers) {
					closedResolvers.delete(id);
					resolve(info);
				}
			},
			pendingOnSessionCallbacks: () => activeOnSessionCallbacks,
			awaitOnSessionDrain: () =>
				new Promise<void>((resolve) => {
					onSessionDrainResolve = resolve;
				}),
		}),
		metricsSnapshot: () => withoutInternalMetrics(handle.metricsSnapshot()),
	};
	bindServerInternals(
		server,
		handle,
		onSessionEvents,
		() => closedResolvers.size,
	);
	return server;
}
