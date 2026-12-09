import type { ConnStatsSnapshot } from "../endpoint/endpoint-helpers.js";
import type { WasmConnectionStats } from "../client/unified.js";

/**
 * The W3C getStats() shape for one session: the connection counters, and
 * the endpoint's datagram drops for the session plus `droppedAbove`, those
 * dropped above the endpoint.
 */
export function sessionConnectionStats(
	stats: ConnStatsSnapshot | null,
	droppedAbove: number,
): WasmConnectionStats {
	const live = stats && !stats.error ? stats : null;
	return {
		bytesSent: live?.bytesSent ?? 0,
		bytesReceived: live?.bytesReceived ?? 0,
		packetsSent: live?.packetsSent ?? 0,
		packetsReceived: live?.packetsReceived ?? 0,
		datagrams: {
			droppedIncoming: (live?.datagrams.droppedIncoming ?? 0) + droppedAbove,
		},
	};
}
