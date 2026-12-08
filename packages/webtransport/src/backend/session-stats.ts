import type { ConnStatsSnapshot } from "../wasm/endpoint-helpers.js";

export type SessionConnectionStats = Pick<
	ConnStatsSnapshot,
	| "bytesSent"
	| "bytesReceived"
	| "packetsSent"
	| "packetsReceived"
	| "datagrams"
>;

export function sessionConnectionStats(
	stats: ConnStatsSnapshot | null,
): SessionConnectionStats {
	if (!stats || stats.error) {
		return {
			bytesSent: 0,
			bytesReceived: 0,
			packetsSent: 0,
			packetsReceived: 0,
			datagrams: {
				droppedIncoming: 0,
				expiredIncoming: 0,
				expiredOutgoing: 0,
				lostOutgoing: 0,
			},
		};
	}
	return {
		bytesSent: stats.bytesSent,
		bytesReceived: stats.bytesReceived,
		packetsSent: stats.packetsSent,
		packetsReceived: stats.packetsReceived,
		datagrams: stats.datagrams,
	};
}
