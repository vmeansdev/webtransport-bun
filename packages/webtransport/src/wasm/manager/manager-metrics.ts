import type { WasmEndpoint } from "../endpoint/endpoint.js";
import type { MetricsSnapshot } from "../../shared/types.js";
import { buildManagerMetricsSnapshot } from "./manager-tls.js";

export interface ManagerMetricsHost {
	readonly endpoint: WasmEndpoint;
	readonly sessionBook: { readonly sessions: { readonly size: number } };
	readonly streamRegistry: { readonly streams: { readonly size: number } };
	readonly reservations: { readonly hostQueuedBytesGlobal: number };
}

/** The stream write counters, as a server and each of its sessions report them. */
export type StreamWriteCounts = Pick<
	MetricsSnapshot,
	"streamWriteWaitCount" | "streamWriteTimeoutCount"
>;

/** Datagram, backpressure and stream write counters aggregated across one endpoint's sessions. */
export class ManagerMetrics {
	private datagramsIn = 0;
	private datagramsOut = 0;
	private datagramsDropped = 0;
	private backpressureWaitCount = 0;
	private backpressureTimeoutCount = 0;
	/** Every session's stream writes, kept after the session ends. */
	private readonly streamWrites = streamWriteCounts();
	private readonly sessionStreamWrites = new WeakMap<
		object,
		StreamWriteCounts
	>();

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

	/**
	 * A stream write on `session` had to wait (`wait`), once per write, or
	 * failed at its own deadline (`timeout`).
	 */
	recordStreamWrite(session: object | null, kind: "wait" | "timeout"): void {
		const key =
			kind === "wait" ? "streamWriteWaitCount" : "streamWriteTimeoutCount";
		this.streamWrites[key] += 1;
		if (!session) return;
		let own = this.sessionStreamWrites.get(session);
		if (!own) {
			own = streamWriteCounts();
			this.sessionStreamWrites.set(session, own);
		}
		own[key] += 1;
	}

	/** `session`'s share of the stream write counters. */
	streamWritesOf(session: object): StreamWriteCounts {
		return {
			...(this.sessionStreamWrites.get(session) ?? streamWriteCounts()),
		};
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
			...this.streamWrites,
		});
	}
}

function streamWriteCounts(): StreamWriteCounts {
	return { streamWriteWaitCount: 0, streamWriteTimeoutCount: 0 };
}
