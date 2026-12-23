import type { NativeDatagramBatchResult } from "./datagrams/datagram-batch.js";
import type {
	NativeDatagramMirrorAdmission,
	NativeDatagramMirrorResult,
	NativeMirrorReport,
} from "./datagrams/datagram-mirror.js";
import type { InternalMetricsSnapshot } from "./server/server-internals.js";
import type {
	NativeBidiStreamHandle,
	NativeRecvStreamHandle,
	NativeSendStreamHandle,
} from "./addon-stream-types.js";
import type {
	QuicConnectionStats,
	SessionMetricsSnapshot,
} from "./types/types-metrics.js";
import type { ServerTlsSnapshot } from "./types/types-tls.js";
import type { NativeFailure } from "./native-failure.js";

/** @internal */
export type RequireLike = (id: string) => unknown;
/** @internal */
export type NativeLoadFailure = { request: string; message: string };
/** @internal */
export type NativeLoadResult = {
	addon: NativeAddon | undefined;
	failures: NativeLoadFailure[];
};
/** @internal */
export type NativeLogEvent = {
	level?: "debug" | "info" | "warn" | "error";
	msg?: string;
	sessionId?: string;
	peerIp?: string;
	peerPort?: number;
};
/** @internal */
export type NativeServerSessionEvent =
	| {
			name: "session";
			id: string;
			peerIp: string;
			peerPort: number;
	  }
	| {
			name: "session_closed";
			id: string;
			// Absent when the connection was closed locally.
			code?: number;
			reason?: string;
	  };
/** @internal */
export type NativeClientSessionEvent = {
	name: "session_closed";
	id: string;
	/** Absent when the connection ended with no close code or reason to report. */
	code?: number;
	reason?: string;
};
/** @internal */
export type {
	NativeBidiStreamHandle,
	NativeRecvStreamHandle,
	NativeSendStreamHandle,
} from "./addon-stream-types.js";

/** @internal */
export interface NativeSessionHandle {
	id: string;
	peerIp: string;
	peerPort: number;
	close(code: number | null, reason: string | null): void;
	sendDatagram(data: Buffer | Uint8Array): Promise<string | null>;
	/** Non-parking send. Returns null when queued, `E_WOULD_BLOCK` when the
	 * caller must fall back to {@link sendDatagram}, or an error code. Optional
	 * so an older override addon still works — it just keeps paying a promise
	 * (and a host event-loop reference) per datagram. */
	trySendDatagram?: (data: Buffer | Uint8Array) => string | null;
	/** Batched datagram send. Resolves `{sent, code?}` with prefix semantics —
	 * it never rejects, for the same reason `readDatagramBatch` does not.
	 * Required rather than optional-with-fallback: it is version-bound with the
	 * bundled prebuild, so a caller that drops it must fail to compile rather
	 * than silently degrade. */
	sendDatagramBatch: (
		datagrams: Uint8Array[],
		/** Milliseconds the caller-visible call has already spent, so a chunked
		 * array shares one backpressure deadline instead of one per crossing. */
		elapsedMs?: number,
	) => Promise<NativeDatagramBatchResult>;
	readDatagram(): Promise<Uint8Array | null>;
	/** Batched datagram read. Resolves a non-empty array, or `null` at
	 * EOF/close — it never rejects. Required, not optional-with-fallback: it is
	 * version-bound with the bundled prebuild, so a caller that drops it must
	 * fail to compile rather than silently degrade to the legacy path. A
	 * mismatched *override* addon is still caught at runtime by the first-pull
	 * guard in {@link iterateIncomingDatagrams}. */
	readDatagramBatch: (max: number) => Promise<Uint8Array[] | null>;
	discardDatagram?: (timeoutMs?: number) => Promise<boolean | null>;
	discardDatagrams?: (timeoutMs?: number) => Promise<number | null>;
	discardBidiStreams?: (timeoutMs?: number) => Promise<number | null>;
	discardUniStreams?: (timeoutMs?: number) => Promise<number | null>;
	enableBidiDiscard?: () => void;
	enableUniDiscard?: () => void;
	createBidiStream(
		alreadyRefused?: boolean,
	): Promise<NativeBidiStreamHandle | NativeFailure>;
	createUniStream(
		alreadyRefused?: boolean,
	): Promise<NativeSendStreamHandle | NativeFailure>;
	waitBidiCapacity?: (remainingMs: number) => Promise<void>;
	waitUniCapacity?: (remainingMs: number) => Promise<void>;
	acceptBidiStream(): Promise<NativeBidiStreamHandle | null>;
	acceptUniStream(): Promise<NativeRecvStreamHandle | null>;
	handleBidiProbe?: () => Promise<boolean>;
	handleUniProbe?: () => Promise<number>;
	metricsSnapshot(): SessionMetricsSnapshot;
	connectionStats?(): QuicConnectionStats | null;
	pathMaxDatagramSize?: () => number | null;
	/** min(configured limits.maxDatagramSize, path maximum). Client handles only. */
	maxDatagramSize?: () => number;
	/** 0-RTT getters (absent on older prebuilt addons). */
	has0Rtt?: boolean;
	accepted0Rtt?: boolean;
	handshakeConfirmed?: boolean;
	/** Session drain (absent on older prebuilt addons). */
	drain?: () => void;
	waitDraining?: () => Promise<void>;
	/** Connection-scoped H3 GOAWAY send (absent on older prebuilt addons). */
	goAway?: () => void;
	/** Client handles only: resolves once the ended session's QUIC connection
	 * has closed (bounded), so its stream handles can be disposed. */
	connectionClosed?: () => Promise<void>;
}
/** @internal */
export type NativeConnectSessionHandle = {
	id: string;
	close(code: number | null, reason: string | null): void;
	peerIp?: string;
	peerPort?: number;
} & Partial<NativeSessionHandle>;
/** @internal */
export interface NativeServerHandle {
	port: number;
	/** Diagnostic, unstable (egress pacer); may be absent on older addons. */
	__pacerStatsSnapshot?(): number;
	__pacerStatsJson?(token?: number): string;
	close(): Promise<void>;
	updateCert(certPem: string, keyPem: string): Promise<void>;
	updateTls(configJson: string): Promise<void>;
	replaceSniCerts(json: string): Promise<void>;
	upsertSniCert(
		serverName: string,
		certPem: string,
		keyPem: string,
	): Promise<void>;
	removeSniCert(serverName: string): Promise<void>;
	setUnknownSniPolicy(policy: string): Promise<void>;
	tlsSnapshot(): ServerTlsSnapshot;
	/** Synchronous one-payload-to-many-sessions send. Returns the failures-only
	 * envelope; never rejects and never throws for a transport condition.
	 * Required rather than optional-with-fallback: it is version-bound with the
	 * bundled prebuild, so a caller that drops it must fail to compile rather
	 * than silently degrade to a per-target loop. */
	sendDatagramMirror(
		targets: string[],
		payload: Uint8Array,
	): NativeDatagramMirrorResult;
	/** Paced sibling of the above. Optional-with-fallback rather than required:
	 * unlike `sendDatagramMirror` this one has a meaningful "not on this addon"
	 * answer, and conflating it with "the knob is off" is the defect `5443704`
	 * fixed for the stats accessors. The facade turns absence into its own
	 * message. */
	sendDatagramMirrorPaced?(
		targets: string[],
		payload: Uint8Array,
	): NativeDatagramMirrorAdmission;
	/** Drain-on-poll reader for deferred paced failures. Absent on addons
	 * without the pacer, where the facade answers with an empty batch. */
	readMirrorReports?(max?: number): NativeMirrorReport[];
	/** Absent on addons built without the reflector; feature detection is
	 * method presence (spec §3), as for `sendDatagramMirrorPaced`. */
	setDatagramReflector?(rule: unknown): void;
	/** Effective server-runtime worker count; version-bound with the prebuild. */
	serverWorkerThreads(): number;
	/** Endpoint-driver placement ("shared" | "dedicated"); version-bound with the prebuild. */
	serverRecvRuntime(): string;
	/** ACK cadence requested of the client ("default" | "relaxed"); version-bound with the prebuild. */
	serverAckCadence(): string;
	/** UDP server send buffer bytes (0 = upstream default bind path); version-bound with the prebuild. */
	serverUdpSendBufferBytes(): number;
	/** UDP send batch size (0 = off); version-bound with the prebuild. */
	serverUdpSendBatch(): number;
	/** Datagram driver read path; version-bound with the prebuild. */
	serverDatagramDriver(): string;
	/** Linux sendmmsg EAGAIN policy; version-bound with the prebuild. */
	serverUdpSendEagainMode(): string;
	serverReflectRingBypass(): string;
	metricsSnapshot(): InternalMetricsSnapshot;
	__sendPathDiagnostics?(phase?: string): string;
}
/** @internal */
export interface NativeAddon {
	ServerHandle: new (
		port: number,
		host: string,
		debug: boolean,
		tlsConfigJson: string,
		limitsJson: string,
		rateLimitsJson: string,
		serverOptsJson: string,
		onSessionEvents: (events: NativeServerSessionEvent[]) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	) => NativeServerHandle;
	SessionHandle: new (
		id: string,
		peerIp: string,
		peerPort: number,
	) => NativeSessionHandle;
	ClientSessionHandle: new (
		id: string,
		peerIp: string,
		peerPort: number,
	) => NativeSessionHandle;
	connect(
		url: string,
		optsJson: string,
		onClosed: (events: NativeClientSessionEvent[]) => void,
		cb: (err: unknown, handleId?: string) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	): void;
	takeClientSession(handleId: string): NativeSessionHandle | undefined;
	/** Blocks until locally closed client sessions finish closing; returns how many did not. */
	flushClientCloses?: (timeoutMs: number) => number;
	clientPoolMetricsSnapshot(): {
		hits: number;
		misses: number;
		evictIdle?: number;
		evictBroken?: number;
	};
	nativeStreamHandlesSnapshot?: () => {
		bidiHandlesLive: number;
		uniSendHandlesLive: number;
		uniRecvHandlesLive: number;
	};
	/** Leak-forensics: futures currently parked per instrumented await
	 * (absent on older prebuilt addons). Diagnostic only. */
	nativeAwaitProbeSnapshot?: () => Record<string, number>;
	/** Event batcher tasks still running, server and client (absent on older
	 * prebuilt addons). Diagnostic only. */
	nativeEventBatchersLive?: () => number;
	/** Open servers a JS environment's teardown would still close (absent on
	 * older prebuilt addons). Diagnostic only. */
	nativeUnclosedServers?: () => number;
	/** A promise settled as server close settles its own (`"resolve"`,
	 * `"reject"`, `"unsettled"`, `"reject-now"`) or as a session operation
	 * does (`"value"`, `"value-panics"`); an unknown mode throws (absent on
	 * older prebuilt addons). Diagnostic only. */
	nativePromiseProbe?: (mode: string) => Promise<string | undefined>;
	/** Which payload delivery path this process resolved: exactly
	 * `"arraybuffer"` or `"buffer-copy"` (absent on older prebuilt addons). */
	nativePayloadDeliveryMode?: () => string;
	/** Inclusive payload size at or below which delivery stays engine-owned
	 * (absent on older prebuilt addons). Diagnostic only. */
	nativePayloadEngineOwnedMaxBytes?: () => number;
	/** The QUIC flow-control config a limits JSON resolves to (absent on older
	 * prebuilt addons). Pure function of its argument; diagnostic only. */
	nativeTransportWindows?: (limitsJson: string) => {
		streamReceiveWindow: number;
		receiveWindow: number;
		sendWindow: number;
		datagramChannelCapacity: number;
	};
	/** Test seam: runs payloads through napi-rs's real per-element array
	 * conversion (absent on older prebuilt addons). Never used in production. */
	materializePayloadBatchForTests?: (
		payloads: (Buffer | Uint8Array)[],
	) => Uint8Array[];
	/** Force-return freed native allocator memory to the OS (absent on older prebuilt addons). */
	releaseNativeMemory?: () => boolean;
	/** 0-RTT vault (absent on older prebuilt addons). */
	exportZeroRttVault?(
		optsJson: string,
		serverName?: string | null,
	): string | null;
	importZeroRttVault?(optsJson: string, token: string): boolean;
}
/** @internal */
export interface NativeConnectOnlyAddon {
	connect(
		url: string,
		optsJson: string,
		onClosed: (events: NativeClientSessionEvent[]) => void,
		cb: (err: unknown, handleId?: string) => void,
		onLog?: (events: NativeLogEvent[]) => void,
	): void;
	takeClientSession(handleId: string): NativeConnectSessionHandle | undefined;
}
