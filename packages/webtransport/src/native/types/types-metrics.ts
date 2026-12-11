export type {
	HistogramSnapshot,
	MetricsSnapshot,
	SessionMetricsSnapshot,
} from "../../shared/types.js";

/** W3C WebTransportConnectionStats shape. Unavailable stats are omitted. */
export type WebTransportConnectionStats = {
	datagrams: {
		droppedIncoming: number;
		expiredIncoming: number;
		expiredOutgoing: number;
		lostOutgoing: number;
	};
	bytesSent?: number;
	bytesSentOverhead?: number;
	bytesAcknowledged?: number;
	packetsSent?: number;
	bytesLost?: number;
	packetsLost?: number;
	bytesReceived?: number;
	packetsReceived?: number;
	smoothedRtt?: number;
	rttVariation?: number;
	minRtt?: number;
	estimatedSendRate?: number | null;
	atSendCapacity?: boolean;
};

/** Prometheus metric name prefix. Override via env WEBTRANSPORT_METRICS_PREFIX. */
export const METRICS_PREFIX =
	process.env.WEBTRANSPORT_METRICS_PREFIX ?? "webtransport_";

/**
 * Wire-level QUIC connection stats reported by the native layer.
 *
 * @internal Unstable diagnostic surface for source-bound evidence. It is not
 * part of the supported W3C or Node client contract. `packetsReceived` is a
 * legacy alias of `udpDatagramsReceived` because the pinned Quinn version does
 * not expose a distinct received QUIC-packet total.
 */
export interface QuicConnectionStats {
	rttMs: number;
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
	packetsLost: number;
	/** @internal Application DATAGRAM frames emitted/consumed by QUIC. */
	datagramFramesSent?: number | null;
	/** @internal Application DATAGRAM frames emitted/consumed by QUIC. */
	datagramFramesReceived?: number | null;
	/** @internal UDP datagrams emitted/consumed by QUIC. */
	udpDatagramsSent?: number | null;
	/** @internal UDP datagrams emitted/consumed by QUIC. */
	udpDatagramsReceived?: number | null;
	maxDatagramSize?: number | null;
	/** @internal Inbound datagrams dropped before the application read them. */
	datagramsDroppedIncoming?: number | null;
}
