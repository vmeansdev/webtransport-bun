import {
	type TicketStoreHost,
	type WasmEndpoint,
	wasmTlsRefusalCode,
} from "../endpoint/endpoint.js";
import {
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../shared/errors.js";
import { closeUdpTransport } from "../transport/udp-close.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import type { ErrorCode, MetricsSnapshot } from "../../shared/types.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";
import { parseCounterSnapshot, withTicketStoreBound } from "./reservations.js";

export type WasmUpdateTlsOptions = {
	certPem?: string;
	keyPem?: string;
	sni?: Array<{ serverName: string; certPem: string; keyPem: string }>;
	sniUpsert?: Array<{ serverName: string; certPem: string; keyPem: string }>;
	sniRemove?: string[];
	unknownSniPolicy?: "reject" | "default";
};

export async function hydrateManagerTickets(params: {
	endpoint: WasmEndpoint;
	ticketStore: TicketStoreHost | null;
	options: WasmNormalizedEndpointOptions;
	authority: string;
	emitLog: (type: string, fields?: Record<string, unknown>) => void;
	reportResourceError: (error: unknown) => void;
}): Promise<boolean> {
	if (!params.ticketStore || !params.options.enable0Rtt) return false;
	let blob: Uint8Array | null;
	try {
		blob = await withTicketStoreBound(
			params.ticketStore.take(params.authority),
			params.options.limits.handshakeTimeoutMs,
			"ticketStore.take",
		);
	} catch (error) {
		params.emitLog("ticket_hydrate_failed", { authority: params.authority });
		params.reportResourceError(error);
		return false;
	}
	if (!blob || blob.length === 0) return false;
	return params.endpoint.importClientTicket(params.authority, blob);
}

export async function dumpManagerTickets(params: {
	endpoint: WasmEndpoint;
	ticketStore: TicketStoreHost | null;
	options: WasmNormalizedEndpointOptions;
	authority: string;
}): Promise<boolean> {
	if (!params.ticketStore || !params.options.enable0Rtt) return false;
	const blob = params.endpoint.dumpClientTicket(params.authority);
	if (!blob || blob.length === 0) return false;
	await withTicketStoreBound(
		params.ticketStore.put(params.authority, blob),
		params.options.limits.handshakeTimeoutMs,
		"ticketStore.put",
	);
	return true;
}

export function buildManagerMetricsSnapshot(params: {
	endpoint: WasmEndpoint;
	sessionsActive: number;
	streamsActive: number;
	datagramsIn: number;
	datagramsOut: number;
	datagramsDropped: number;
	queuedBytesGlobal: number;
	backpressureWaitCount: number;
	backpressureTimeoutCount: number;
	streamWriteWaitCount: number;
	streamWriteTimeoutCount: number;
}): MetricsSnapshot {
	const rust = parseCounterSnapshot(() => params.endpoint.governorSnapshot());
	const tls = parseCounterSnapshot(() => params.endpoint.tlsSnapshot());
	return {
		nowMs: Date.now(),
		sessionsActive: params.sessionsActive,
		// No tasks on wasm: aliases the shared type requires (docs/METRICS.md).
		sessionTasksActive: params.sessionsActive,
		streamTasksActive: params.streamsActive,
		handshakesInFlight: rust.handshakesInFlight ?? 0,
		streamsActive: params.streamsActive,
		datagramsIn: params.datagramsIn,
		datagramsOut: params.datagramsOut,
		datagramsDropped:
			params.datagramsDropped +
			(rust.rateLimitedDatagramIngressCount ?? 0) +
			(rust.datagramsDroppedCount ?? 0),
		datagramsDroppedTooLarge: rust.datagramsDroppedTooLargeCount ?? 0,
		datagramsDroppedTransportBuffer:
			rust.datagramsDroppedTransportBufferCount ?? 0,
		queuedBytesGlobal: params.queuedBytesGlobal,
		backpressureWaitCount: params.backpressureWaitCount,
		backpressureTimeoutCount: params.backpressureTimeoutCount,
		streamWriteWaitCount: params.streamWriteWaitCount,
		streamWriteTimeoutCount: params.streamWriteTimeoutCount,
		rateLimitedCount:
			(rust.rateLimitedHandshakeCount ?? 0) +
			(rust.rateLimitedStreamOpenCount ?? 0) +
			(rust.rateLimitedDatagramIngressCount ?? 0),
		limitExceededCount: rust.limitExceededCount ?? 0,
		sniCertSelections: tls.sniCertSelections ?? 0,
		defaultCertSelections: tls.defaultCertSelections ?? 0,
		unknownSniRejectedCount: tls.unknownSniRejectedCount ?? 0,
	};
}

export async function updateManagerTls(
	endpoint: WasmEndpoint,
	tls: WasmUpdateTlsOptions,
	emitLog: (type: string, fields?: Record<string, unknown>) => void,
): Promise<void> {
	const fn = (
		endpoint as unknown as {
			updateTls?: (json: string) => string;
		}
	).updateTls;
	if (typeof fn !== "function") {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: wt_update_tls not available in this wasm build",
		);
	}
	const result = JSON.parse(fn.call(endpoint, JSON.stringify(tls))) as {
		error?: string;
		defaultCertHashBase64?: string;
	};
	if (result.error) {
		emitLog("tls_update_failed", { error: result.error });
		throw new WebTransportError(
			wasmTlsRefusalCode(result.error) ?? E_TLS,
			result.error,
		);
	}
	emitLog("tls_update", {
		sniCount: tls.sni?.length ?? 0,
		sniUpserted: tls.sniUpsert?.length ?? 0,
		sniRemoved: tls.sniRemove?.length ?? 0,
		unknownSniPolicy: tls.unknownSniPolicy ?? "reject",
		defaultCertHashBase64: result.defaultCertHashBase64,
	});
}

type WasmTlsSnapshot = {
	unknownSniPolicy: "reject" | "default";
	defaultCertPresent: boolean;
	sniServerNames: string[];
	defaultCertHashBase64?: string;
};

/**
 * The declared fields only: the engine's JSON also carries the SNI counters,
 * which belong to `metricsSnapshot()`.
 */
export function readManagerTlsSnapshot(
	endpoint: WasmEndpoint,
): WasmTlsSnapshot {
	const fallback: WasmTlsSnapshot = {
		unknownSniPolicy: "reject",
		defaultCertPresent: true,
		sniServerNames: [],
	};
	const fn = (
		endpoint as unknown as {
			tlsSnapshot?: () => string;
		}
	).tlsSnapshot;
	if (typeof fn !== "function") return fallback;
	let raw: WasmTlsSnapshot;
	try {
		raw = JSON.parse(fn.call(endpoint)) as WasmTlsSnapshot;
	} catch {
		return fallback;
	}
	const snapshot: WasmTlsSnapshot = {
		unknownSniPolicy: raw.unknownSniPolicy,
		defaultCertPresent: raw.defaultCertPresent,
		sniServerNames: raw.sniServerNames,
	};
	if (raw.defaultCertHashBase64 !== undefined) {
		snapshot.defaultCertHashBase64 = raw.defaultCertHashBase64;
	}
	return snapshot;
}

export function persistManagerTicketsOnClose(params: {
	ticketStore: TicketStoreHost | null;
	options: WasmNormalizedEndpointOptions;
	lastAuthority: string | null;
	dumpTickets: (authority: string) => Promise<boolean>;
	emitLog: (type: string, fields?: Record<string, unknown>) => void;
	reportResourceError: (err: unknown) => void;
}): Promise<void> {
	const authority = params.lastAuthority;
	if (!authority || !params.ticketStore || !params.options.enable0Rtt) {
		return Promise.resolve();
	}
	return params.dumpTickets(authority).then(
		() => undefined,
		(error) => {
			params.emitLog("ticket_persist_failed", { authority });
			params.reportResourceError(error);
			throw error;
		},
	);
}

export function closeManagerResources(params: {
	endpoint: WasmEndpoint;
	sessions: Map<
		string,
		{
			_markClosed(
				info: { code?: number; reason?: string },
				detail?: string,
			): void;
		}
	>;
	streams: Map<number, { _closeFromConnection(): void }>;
	streamSessionIds: Map<number, unknown>;
	liveClientConns: Set<number>;
	hostReservations: Set<{ release(): boolean }>;
	rejectDatagramWaiters: () => void;
	closeListeners: Set<() => void>;
	takeOwnedTransport: () => UdpTransport | null;
	captureSnapshot: () => void;
	reportError: (err: unknown) => void;
}): Promise<void> {
	const guard = (step: () => void) => {
		try {
			step();
		} catch (error) {
			try {
				params.reportError(error);
			} catch {
				// onCallbackError hook threw while reporting — teardown continues.
			}
		}
	};
	// Mark the sessions first: beginClose() closes every connection locally,
	// and the close events it dispatches would settle them with 0 / "". What
	// marking them releases waits for the close, so no datagram still in the
	// transport is pulled into a closing session.
	guard(() => params.endpoint.holdReleases());
	for (const session of params.sessions.values()) {
		guard(() => session._markClosed({ code: 0, reason: "endpoint closed" }));
	}
	guard(() => params.endpoint.beginClose());
	guard(() => params.rejectDatagramWaiters());
	for (const stream of params.streams.values()) {
		guard(() => stream._closeFromConnection());
	}
	for (const reservation of [...params.hostReservations]) {
		guard(() => reservation.release());
	}
	params.sessions.clear();
	params.streams.clear();
	params.streamSessionIds.clear();
	params.liveClientConns.clear();
	guard(() => params.captureSnapshot());
	guard(() => params.endpoint.finishClose());
	const transport = params.takeOwnedTransport();
	const released = transport
		? closeUdpTransport(transport, true)
		: Promise.resolve();
	const listeners = [...params.closeListeners];
	params.closeListeners.clear();
	for (const listener of listeners) guard(listener);
	return released;
}
