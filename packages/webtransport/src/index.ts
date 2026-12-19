/**
 * @packageDocumentation
 * @module @webtransport-bun/webtransport
 *
 * Production-ready WebTransport for Bun, backed by napi-rs + wtransport (Rust).
 * Supports in-process server, client (Node API and W3C-style facade), datagrams, and streams.
 *
 * @see docs/SPEC.md Authoritative API contract
 * @see docs/PARITY_MATRIX.md W3C spec alignment
 */

import {
	buildNativeAddonLoadErrorMessage,
	native,
	nativeAddonOverrideRequestsFromEnv,
	nativeAddonPath,
	requireNativeAddon,
	tryLoadNativeAddon,
} from "./native/addon.js";
import { connectWithNative } from "./native/client/client-connect.js";
import { singleAddonCopy } from "./native/native-loader.js";
import { NativeClientSession } from "./native/session/client-session.js";
import {
	createIncomingDatagramIterator,
	DATAGRAM_BATCH_MISMATCH_MESSAGE,
	DEFAULT_DATAGRAM_BATCH,
	datagramBatchDiagnosticsEnabled,
	datagramBatchDiagnosticsSnapshot,
	datagramBatchSize,
	MAX_DATAGRAM_BATCH,
	parseDatagramBatchSize,
} from "./native/datagrams/datagrams.js";
import {
	extractMessageErrorCode,
	KNOWN_ERROR_CODES,
} from "./native/error-helpers.js";
import { pacerStatsForwards } from "./native/server/server-internals-binding.js";
import { NativeServerSession } from "./native/session/server-session.js";
import {
	DEFAULT_LIMITS,
	type LimitsOptions,
} from "./native/types/types-limits.js";
import type {
	ClientSession,
	ServerSession,
} from "./native/types/types-session.js";
import { createServerIncomingBidiStreams } from "./native/streams/web-streams-server-bidi.js";
import { createServerIncomingUniStreams } from "./native/streams/web-streams-server-uni.js";
import { WebTransport } from "./native/facade/webtransport-facade.js";
import { createNativeByteReadable } from "./native/recv/native-readable.js";
import {
	type NativeReadGroup,
	ReadGroupPump,
	readGroupConfig,
	readGroupDiagnosticsSnapshot,
	readGroupStateSnapshot,
	resetReadGroupDiagnostics,
	setReadGroupMaxEntriesForTests,
} from "./native/recv/read-group.js";
import { serverInternals } from "./native/server/server-internals.js";
import {
	parseStreamBatchBytes,
	readStreamChunk,
	resetStreamBatchDiagnostics,
	streamBatchConfig,
	streamBatchDiagnosticsSnapshot,
} from "./native/recv/stream-chunk-batch.js";
import type { CloseInfo } from "./shared/types.js";

export type {
	DatagramMirrorAdmission,
	DatagramMirrorFailure,
	DatagramMirrorResult,
	MirrorReport,
} from "./native/datagrams/datagram-mirror.js";
export type {
	WebTransportErrorOptions,
	WebTransportErrorSource,
} from "./shared/errors.js";
export {
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SERVER_CLOSING,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "./shared/errors.js";
export {
	clientPoolMetricsSnapshot,
	openReadSink,
	releaseNativeMemory,
} from "./native/addon.js";
export { connect } from "./native/client/client-connect.js";
export {
	exportTicketVault,
	importTicketVault,
} from "./native/client/client-tickets.js";
export { metricsToPrometheus } from "./native/server/prometheus.js";
export { createServer } from "./native/server/server.js";
export type {
	ClientOptions,
	WebTransportClientOptions,
	WebTransportWrapOptions,
} from "./native/types/types-client-options.js";
export type {
	EgressPacerOptions,
	LimitsOptions,
	LogEvent,
} from "./native/types/types-limits.js";
export {
	DEFAULT_LIMITS,
	DEFAULT_RATE_LIMITS,
} from "./native/types/types-limits.js";
export type {
	HistogramSnapshot,
	MetricsSnapshot,
	SessionMetricsSnapshot,
	WebTransportConnectionStats,
} from "./native/types/types-metrics.js";
export { METRICS_PREFIX } from "./native/types/types-metrics.js";
export type { WebTransportServer } from "./native/types/types-server.js";
export type { ServerOptions } from "./native/types/types-server-options.js";
export type {
	ClientSession,
	ServerSession,
	WebTransportBidirectionalStream,
	WebTransportReceiveStream,
} from "./native/types/types-session.js";
export type {
	ServerTlsOptions,
	ServerTlsSnapshot,
	ServerTlsSniEntry,
	ServerTlsUpdate,
	TlsOptions,
	UnknownSniPolicy,
} from "./native/types/types-tls.js";
export type { WebTransportDatagramDuplexStream } from "./native/facade/w3c-datagrams.js";
export { WebTransportSendGroup } from "./native/facade/w3c-datagrams.js";
export { WebTransport } from "./native/facade/webtransport-facade.js";
export type { QuicLbOptions } from "./native/options/quic-lb.js";
export {
	decodeQuicLbConfigRotation,
	decodeQuicLbServerId,
	quicLbCidLength,
} from "./native/options/quic-lb.js";
export type {
	WebTransportLike,
	WtBidiStream,
	WtCloseInfo,
} from "./shared/shared.js";
export type {
	StreamSinkHandle,
	StreamSinkOptions,
	StreamSinkStats,
} from "./sink/sink.js";
export type {
	SinkTaskStateName,
	StreamSinkDescriptor,
	StreamSinkFraming,
} from "./sink/sink-layout.js";
export type { SinkRecord, SinkRecordType } from "./sink-reader.js";
export { SinkReader } from "./sink-reader.js";
export type { Resettable, StopSendable } from "./native/streams/streams.js";
export { WT_RESET, WT_STOP_SENDING } from "./native/streams/streams.js";
export type {
	CloseInfo,
	ErrorCode,
	ExperimentalSinkErrorCode,
	RateLimitOptions,
	WebTransportCloseInfo,
	WebTransportCongestionControl,
} from "./shared/types.js";
export { nativeToWebTransportLike } from "./native/facade/webtransport-like-native.js";

/** Wrap an existing {@link ClientSession} as a browser-style WebTransport. */
export function toWebTransport(session: ClientSession): WebTransport {
	return new WebTransport(session);
}

function createNativeClientSessionForTests(
	nativeHandle: any,
	strictW3CErrors = false,
): ClientSession {
	return new NativeClientSession(
		nativeHandle,
		Promise.resolve(),
		new Promise<CloseInfo>(() => {}),
		strictW3CErrors,
	);
}

function createNativeServerSessionForTests(nativeHandle: any): ServerSession {
	return new NativeServerSession(
		nativeHandle,
		new Promise<CloseInfo>(() => {}),
		DEFAULT_LIMITS.backpressureTimeoutMs,
	);
}

/** @internal */
export type { QuicConnectionStats } from "./native/types/types-metrics.js";

/** @internal */
export const __TESTING__ = {
	serverInternals,
	createNativeClientSessionForTests,
	createNativeServerSessionForTests,
	createServerIncomingBidiStreamsForTests: createServerIncomingBidiStreams,
	createServerIncomingUniStreamsForTests: createServerIncomingUniStreams,
	tryLoadNativeAddonForTests: tryLoadNativeAddon,
	nativeAddonForTests: native,
	nativeAddonPathForTests: nativeAddonPath,
	requireNativeAddonForTests: requireNativeAddon,
	singleAddonCopyForTests: singleAddonCopy,
	buildNativeAddonLoadErrorMessageForTests: buildNativeAddonLoadErrorMessage,
	nativeAddonOverrideRequestsFromEnvForTests:
		nativeAddonOverrideRequestsFromEnv,
	connectWithNativeForTests: connectWithNative,
	nativeStreamHandlesSnapshotForTests: () =>
		native?.nativeStreamHandlesSnapshot?.(),
	nativeAwaitProbeSnapshotForTests: () => native?.nativeAwaitProbeSnapshot?.(),
	nativeEventBatchersLiveForTests: () => native?.nativeEventBatchersLive?.(),
	nativeUnclosedServersForTests: () => native?.nativeUnclosedServers?.(),
	pacerStatsForwardsForTests: pacerStatsForwards,
	nativeErrorCodes: KNOWN_ERROR_CODES,
	extractMessageErrorCodeForTests: extractMessageErrorCode,
	parseDatagramBatchSizeForTests: parseDatagramBatchSize,
	datagramBatchConfigForTests: (): Readonly<{
		batchSize: number;
		diagnosticsEnabled: boolean;
		defaultBatchSize: number;
		maxBatchSize: number;
	}> =>
		Object.freeze({
			batchSize: datagramBatchSize,
			diagnosticsEnabled: datagramBatchDiagnosticsEnabled,
			defaultBatchSize: DEFAULT_DATAGRAM_BATCH,
			maxBatchSize: MAX_DATAGRAM_BATCH,
		}),
	createIncomingDatagramIteratorForTests: createIncomingDatagramIterator,
	datagramBatchDiagnosticsSnapshotForTests: datagramBatchDiagnosticsSnapshot,
	datagramBatchMismatchMessageForTests: DATAGRAM_BATCH_MISMATCH_MESSAGE,
	parseStreamBatchBytesForTests: parseStreamBatchBytes,
	streamBatchConfigForTests: streamBatchConfig,
	streamBatchDiagnosticsSnapshotForTests: streamBatchDiagnosticsSnapshot,
	resetStreamBatchDiagnosticsForTests: resetStreamBatchDiagnostics,
	readStreamChunkForTests: readStreamChunk,
	createNativeByteReadableForTests: createNativeByteReadable,
	ReadGroupPumpForTests: ReadGroupPump,
	readGroupConfigForTests: readGroupConfig,
	readGroupStateSnapshotForTests: readGroupStateSnapshot,
	setReadGroupMaxEntriesForTests,
	readGroupDiagnosticsSnapshotForTests: readGroupDiagnosticsSnapshot,
	resetReadGroupDiagnosticsForTests: resetReadGroupDiagnostics,
	createNativeReadGroupForTests: (): NativeReadGroup | null => {
		const ReadGroup = (
			native as { StreamReadGroup?: new () => NativeReadGroup } | undefined
		)?.StreamReadGroup;
		return ReadGroup ? new ReadGroup() : null;
	},
	nativePayloadDeliveryModeForTests: () =>
		native?.nativePayloadDeliveryMode?.(),
	nativePayloadEngineOwnedMaxBytesForTests: () =>
		native?.nativePayloadEngineOwnedMaxBytes?.(),
	transportWindowsForLimitsForTests: (limits?: Partial<LimitsOptions>) =>
		native?.nativeTransportWindows?.(
			JSON.stringify({ ...DEFAULT_LIMITS, ...limits }),
		),
	materializePayloadBatchForTests: (payloads: (Buffer | Uint8Array)[]) =>
		native?.materializePayloadBatchForTests?.(payloads),
};

export type {
	FacadeReceiveStream,
	WebTransportReceiveStreamStats,
	WebTransportSendStream,
	WebTransportSendStreamStats,
} from "./shared/facade-streams.js";
