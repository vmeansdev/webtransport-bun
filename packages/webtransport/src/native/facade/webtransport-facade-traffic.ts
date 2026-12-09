import type { FacadeConnStats } from "./webtransport-facade-helpers.js";

/** @internal The byte and datagram counts a `WebTransport` facade reports in getStats(). */
export class FacadeTraffic {
	readonly connStats: FacadeConnStats = {
		bytesSent: 0,
		bytesReceived: 0,
		datagramsOut: 0,
		datagramsIn: 0,
	};
	readonly #groupBytesSent = new Map<number, number>();

	/** Stream bytes sent under send group `groupId` (0 for none). */
	recordSent(groupId: number, bytes: number): void {
		this.connStats.bytesSent += bytes;
		this.recordGroupBytes(groupId, bytes);
	}

	/** One datagram of `bytes` sent under send group `groupId`. */
	recordDatagramOut(groupId: number, bytes: number): void {
		this.connStats.bytesSent += bytes;
		this.connStats.datagramsOut += 1;
		this.recordGroupBytes(groupId, bytes);
	}

	recordGroupBytes(groupId: number, bytes: number): void {
		this.#groupBytesSent.set(
			groupId,
			(this.#groupBytesSent.get(groupId) ?? 0) + bytes,
		);
	}

	groupBytesSent(groupId: number): number {
		return this.#groupBytesSent.get(groupId) ?? 0;
	}

	recordIncomingDatagram(bytes: number): void {
		this.connStats.bytesReceived += bytes;
		this.connStats.datagramsIn += 1;
	}

	recordIncomingStreamBytes(bytes: number): void {
		this.connStats.bytesReceived += bytes;
	}
}
