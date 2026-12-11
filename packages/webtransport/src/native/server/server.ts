import {
	decodeMirrorReports,
	normalizeMirrorReportsMax,
	sendDatagramMirrorChecked,
} from "../datagrams/datagram-mirror.js";
import {
	assertKnownEntryKeys,
	assertKnownKeys,
} from "../../shared/options/options.js";
import { createServerCloseContract } from "./server-close.js";
import { withoutInternalMetrics } from "./server-internals.js";
import {
	assertCertPairArgument,
	assertServerNameArgument,
	assertSniEntriesArgument,
	assertSniEntryArgument,
	assertTlsArgumentObject,
	assertTlsUpdateArgument,
	decodePem,
	validateUnknownSniPolicy,
} from "../../shared/options/server-tls-args.js";
import { getNativeOrThrow } from "../addon.js";
import {
	toWebTransportError,
	warnIfLeakyBunRuntime,
} from "../error-helpers.js";
import {
	assertServerTlsUpdateKeys,
	CERT_UPDATE_KEYS,
	SNI_ENTRY_KEYS,
} from "../options/option-keys.js";
import {
	buildServerConfig,
	decodeSniEntries,
	tlsUpdateToJson,
} from "./server-config.js";
import {
	createServerDispatchState,
	createServerSessionDispatcher,
} from "./server-dispatcher.js";
import {
	bindServerInternals,
	createServerLogHelpers,
	sendServerMirrorPaced,
} from "./server-internals-binding.js";
import { sessionIdleOptions } from "../session/session-idle.js";
import type { WebTransportServer } from "../types/types-server.js";
import type { ServerOptions } from "../types/types-server-options.js";

// The returned server object is the only thing that references a native
// handle, and finalizing the handle stops the accept loop and releases the
// event-loop reference. An app that never touches `server` again (the Getting
// Started sample) would lose its listener to the next GC, so every handle is
// held here from a successful start until its native close settles.
const LIVE_SERVERS = new Set<object>();

/** @internal */
export function liveServerCountForTests(): number {
	return LIVE_SERVERS.size;
}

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
	const state = createServerDispatchState();

	const { emitUserLog, logCallback } = createServerLogHelpers(opts.log);

	const onSessionEvents = createServerSessionDispatcher({
		native,
		opts,
		backpressureTimeoutMs: cfg.mergedLimits.backpressureTimeoutMs,
		idle: sessionIdleOptions(cfg.mergedLimits, opts.log, opts.debug === true),
		emitUserLog,
		state,
	});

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

	const server: WebTransportServer = {
		address: { host: cfg.bindHost, port: handle.port },
		congestionControl: opts.congestionControl ?? "default",
		updateCert: (tls) =>
			mapNative(async () => {
				assertTlsArgumentObject(tls, "tls");
				assertKnownKeys(tls, CERT_UPDATE_KEYS);
				assertCertPairArgument(tls);
				await handle.updateCert(decodePem(tls.certPem), decodePem(tls.keyPem));
			}),
		updateTls: (tls) =>
			mapNative(async () => {
				assertTlsArgumentObject(tls, "tls");
				assertServerTlsUpdateKeys(tls);
				assertTlsUpdateArgument(tls);
				await handle.updateTls(tlsUpdateToJson(tls));
			}),
		replaceSniCerts: (sni) =>
			mapNative(async () => {
				assertSniEntriesArgument(sni, "sni", true);
				assertKnownEntryKeys(sni, SNI_ENTRY_KEYS, "sni");
				await handle.replaceSniCerts(JSON.stringify(decodeSniEntries(sni)));
			}),
		upsertSniCert: (entry) =>
			mapNative(async () => {
				assertTlsArgumentObject(entry, "entry");
				assertKnownKeys(entry, SNI_ENTRY_KEYS);
				assertSniEntryArgument(entry, "entry");
				await handle.upsertSniCert(
					entry.serverName,
					decodePem(entry.certPem),
					decodePem(entry.keyPem),
				);
			}),
		removeSniCert: (serverName) =>
			mapNative(async () => {
				assertServerNameArgument(serverName, "serverName");
				await handle.removeSniCert(serverName);
			}),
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
			closeNative: async () => {
				state.closing = true;
				try {
					await handle.close();
				} finally {
					LIVE_SERVERS.delete(handle);
				}
			},
			resolveOwnedSessions: (info) => {
				for (const [id, resolve] of state.closedResolvers) {
					state.closedResolvers.delete(id);
					resolve(info);
				}
			},
			pendingOnSessionCallbacks: () => state.activeOnSessionCallbacks,
			awaitOnSessionDrain: () =>
				new Promise<void>((resolve) => {
					state.onSessionDrainResolve = resolve;
				}),
		}),
		metricsSnapshot: () => withoutInternalMetrics(handle.metricsSnapshot()),
	};
	bindServerInternals(
		server,
		handle,
		onSessionEvents,
		() => state.closedResolvers.size,
	);
	LIVE_SERVERS.add(handle);
	return server;
}
