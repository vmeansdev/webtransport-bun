import type { WasmEndpoint } from "../endpoint/endpoint.js";
import type { MetricsSnapshot } from "../../shared/types.js";
import { buildManagerMetricsSnapshot } from "./manager-tls.js";

export interface ManagerMetricsHost {
	readonly endpoint: WasmEndpoint;
	readonly sessionBook: { readonly sessions: { readonly size: number } };
	readonly streamRegistry: { readonly streams: { readonly size: number } };
	readonly reservations: { readonly hostQueuedBytesGlobal: number };
}

/** Datagram and backpressure counters aggregated across one endpoint's sessions. */
export class ManagerMetrics {
	private datagramsIn = 0;
	private datagramsOut = 0;
	private datagramsDropped = 0;
	private backpressureWaitCount = 0;
	private backpressureTimeoutCount = 0;

	constructor(private readonly host: ManagerMetricsHost) {}

	recordDatagramOut(): void {
		this.datagramsOut += 1;
	}

	recordDatagramIn(): void {
		this.datagramsIn += 1;
	}

	recordDatagramDropped(): void {
		this.datagramsDropped += 1;
	}

	recordBackpressureWait(): void {
		this.backpressureWaitCount += 1;
	}

	recordBackpressureTimeout(): void {
		this.backpressureTimeoutCount += 1;
	}

	snapshot(): MetricsSnapshot {
		return buildManagerMetricsSnapshot({
			endpoint: this.host.endpoint,
			sessionsActive: this.host.sessionBook.sessions.size,
			streamsActive: this.host.streamRegistry.streams.size,
			datagramsIn: this.datagramsIn,
			datagramsOut: this.datagramsOut,
			datagramsDropped: this.datagramsDropped,
			queuedBytesGlobal: this.host.reservations.hostQueuedBytesGlobal,
			backpressureWaitCount: this.backpressureWaitCount,
			backpressureTimeoutCount: this.backpressureTimeoutCount,
		});
	}
}
