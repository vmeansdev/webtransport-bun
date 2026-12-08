import type { Duplex, Readable, Writable } from "node:stream";
import type { WebTransportError } from "../errors.js";
import type { Resettable, StopSendable } from "../streams.js";
import type { CloseInfo } from "../types.js";
import type { SessionMetricsSnapshot } from "./types-metrics.js";

/** Web IDL BufferSource (ArrayBuffer | ArrayBufferView) for spec alignment */
export type BufferSource = ArrayBuffer | ArrayBufferView;
/** @internal */
export type StreamOpenOptions = { waitUntilAvailable?: boolean };

export type WebTransportBidirectionalStream = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
} & Partial<Resettable & StopSendable>;

export type WebTransportReceiveStream = ReadableStream<Uint8Array> &
	Partial<StopSendable>;

interface CommonSession {
	readonly id: string;
	readonly peer: { ip: string; port: number };

	/**
	 * Whether this session involved 0-RTT early data. Client side: this
	 * connect offered early data; server side: the CONNECT arrived as
	 * replayable early data. Always false unless 0-RTT was enabled.
	 */
	readonly has0Rtt: boolean;
	/** Whether the peer accepted the early data (false until known / when refused). */
	readonly accepted0Rtt: boolean;
	/** Whether the TLS handshake has completed (always true for non-0-RTT sessions). */
	readonly handshakeConfirmed: boolean;

	readonly ready: Promise<void>;
	readonly closed: Promise<CloseInfo>;

	/**
	 * Resolves when the peer says this session is going away — a received
	 * `WT_DRAIN_SESSION` capsule or `GOAWAY`. The session stays usable: streams
	 * already open keep working and new ones can still be opened. This is a
	 * warning, not an ending; await `closed` for the ending.
	 */
	readonly draining: Promise<void>;

	close(info?: CloseInfo): void;

	/**
	 * Tell the peer this session is going away soon, without ending it. Sends a
	 * `WT_DRAIN_SESSION` capsule and returns immediately.
	 */
	drain(): void;

	// Datagrams
	sendDatagram(data: BufferSource): Promise<void>;

	/**
	 * Send many datagrams across one native crossing.
	 *
	 * Native-only, like batched receiving: the wasm backend has no crossing to
	 * amortize, so `/portable` keeps `sendDatagram` as the portable contract.
	 *
	 * Resolves rather than rejects for transport conditions, because a partial
	 * send is normal on an unreliable transport and throwing would discard the
	 * `sent` count that makes the result actionable. The result has **prefix**
	 * semantics: `sent = k` means elements `0..k` went out, in order; `error`
	 * (when present) is why element `k` failed; elements after `k` were not
	 * attempted. So the caller drops `datagrams[sent]`, or retries it, and
	 * re-calls with the remainder.
	 *
	 * There is no length limit — arrays longer than the native cap are chunked
	 * — but it does throw synchronously: a `TypeError` for a non-array argument
	 * or a non-`Uint8Array` element, and a `WebTransportError` with
	 * `E_SESSION_CLOSED` on an already-closed session.
	 *
	 * A single datagram should still go through {@link sendDatagram}: array
	 * marshalling has a fixed cost that a batch of one has nothing to amortize
	 * it over.
	 */
	sendDatagramBatch(
		datagrams: readonly Uint8Array[],
	): Promise<{ sent: number; error?: WebTransportError }>;

	incomingDatagrams(): AsyncIterable<Uint8Array>;
}

/** Server session surface used by createServer(onSession). */
export interface ServerSession extends CommonSession {
	readonly incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	readonly incomingUnidirectionalStreams: ReadableStream<WebTransportReceiveStream>;

	createBidirectionalStream(options?: StreamOpenOptions): Promise<Duplex>;
	createUnidirectionalStream(options?: StreamOpenOptions): Promise<Writable>;
	metricsSnapshot(): SessionMetricsSnapshot;

	/**
	 * Tell the peer not to open any further session on this connection. Sends an
	 * H3 `GOAWAY` and returns immediately.
	 *
	 * `GOAWAY` is connection-scoped, so this is a server-initiated
	 * graceful-shutdown signal ("I'm going away, don't start new sessions"). The
	 * peer observes it as its `draining` settling, and the current session stays
	 * usable. Native is single-session-per-connection, so the "refuse a second
	 * session" enforcement is not reachable through this API — the observable
	 * effect is the drain signal on the peer.
	 */
	goAway(): void;
}

/** Node client API session surface returned by connect(). */
export interface ClientSession extends CommonSession {
	// Streams
	createBidirectionalStream(options?: StreamOpenOptions): Promise<Duplex>;
	incomingBidirectionalStreams(): AsyncIterable<Duplex>;

	createUnidirectionalStream(options?: StreamOpenOptions): Promise<Writable>;
	incomingUnidirectionalStreams(): AsyncIterable<Readable>;

	// Metrics (per session)
	metricsSnapshot(): SessionMetricsSnapshot;
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------
