import type {
	DatagramMirrorAdmission,
	DatagramMirrorResult,
	MirrorReport,
} from "../datagrams/datagram-mirror.js";
import type { WebTransportCongestionControl } from "../../shared/types.js";
import type { MetricsSnapshot } from "./types-metrics.js";
import type {
	ServerTlsSnapshot,
	ServerTlsSniEntry,
	ServerTlsUpdate,
	UnknownSniPolicy,
} from "./types-tls.js";

/** Returned by {@link createServer}. Use address, close(), and metricsSnapshot(). */
export interface WebTransportServer {
	readonly address: { host: string; port: number };
	/** Effective congestion-control mode applied to all server connections. */
	readonly congestionControl: WebTransportCongestionControl;
	/** Rotate only the default server TLS certificate/key at runtime. Existing sessions stay alive. */
	updateCert(tls: {
		certPem: string | Uint8Array;
		keyPem: string | Uint8Array;
	}): Promise<void>;
	/**
	 * Patch the server TLS configuration atomically. Every field is optional and
	 * an omitted field keeps its current value (`sni: []` clears the SNI map).
	 * The same semantics apply on the wasm server. A refused update changes
	 * nothing. Existing sessions stay alive.
	 */
	updateTls(tls: ServerTlsUpdate): Promise<void>;
	/** Replace only the full SNI cert map, preserving the default cert/key and unknown-SNI policy. */
	replaceSniCerts(sni: ServerTlsSniEntry[]): Promise<void>;
	/** Add or replace one hostname-specific SNI certificate. */
	upsertSniCert(entry: ServerTlsSniEntry): Promise<void>;
	/** Remove one hostname-specific SNI certificate. */
	removeSniCert(serverName: string): Promise<void>;
	/** Update only the unknown-SNI policy. */
	setUnknownSniPolicy(policy: UnknownSniPolicy): Promise<void>;
	/** Introspect the active server TLS SNI state without exposing key material. */
	tlsSnapshot(): ServerTlsSnapshot;
	/**
	 * Send one payload to many of this server's sessions across a single native
	 * crossing.
	 *
	 * Synchronous and non-parking — the fan-out of the promise-free fast path
	 * `session.sendDatagram()` tries first, not of its parking fallback. Every target is attempted independently:
	 * a subscriber that left between the caller's snapshot and this call lands
	 * in `failures` and the rest still receive. Duplicated ids are delivered to
	 * twice, and ids belonging to another server in this process are reported as
	 * `E_SESSION_CLOSED` and receive nothing.
	 *
	 * `failures` is the actionable half: `E_SESSION_CLOSED` entries are the reap
	 * list, `E_QUEUE_FULL` entries are the ones to retry on the parking path
	 * (`session.sendDatagram()`), which is the only path allowed to wait.
	 *
	 * Throws `TypeError` for a malformed argument and `RangeError` for more than
	 * 10,000 targets — programming errors, checked before anything is sent.
	 * Never throws for a transport condition. Native-only; see
	 * `docs/PARITY_MATRIX.md` section 3.
	 */
	sendDatagramMirror(
		targets: readonly string[],
		payload: Uint8Array,
	): DatagramMirrorResult;
	/**
	 * Hand one payload and many targets to the native egress pacer's schedule.
	 *
	 * The sibling of {@link sendDatagramMirror}, and a separate method rather
	 * than a mode of it because the envelope means something else. `admitted`
	 * counts targets the schedule accepted: nothing has been resolved,
	 * owner-checked or budget-checked when this returns, so this envelope
	 * carries no delivery count and deliberately offers nothing that could be
	 * read as one — delivery is `admitted` minus the failures that later arrive
	 * through {@link readMirrorReports}.
	 *
	 * Synchronous and promise-free, exactly as the mirror is. Throws `TypeError`
	 * for a malformed argument and `RangeError` past 10,000 targets — the same
	 * programming errors, checked before anything crosses — and never throws for
	 * a transport condition.
	 *
	 * Throws a `WebTransportError` with code `E_UNSUPPORTED_ARGUMENT` when the
	 * pacer is unavailable, with two distinguishable messages: the addon was
	 * built without the pacer, or the pacer is off (no
	 * {@link ServerOptions.egressPacer} and no `WEBTRANSPORT_PACER_PPS`).
	 * Native-only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	sendDatagramMirrorPaced(
		targets: readonly string[],
		payload: Uint8Array,
	): DatagramMirrorAdmission;
	/**
	 * Drain up to `max` deferred failures from paced broadcasts, oldest first.
	 *
	 * **Failures only.** Targets that took the payload are never reported, so a
	 * healthy paced broadcast to 10,000 subscribers drains nothing; the caller
	 * counts deliveries as `admitted` minus the failures it sees here.
	 *
	 * Synchronous, promise-free and never throwing — `[]` means nothing is
	 * pending, including on an addon with no pacer at all. (Whether the pacer
	 * exists is told by `sendDatagramMirrorPaced` throwing, and by
	 * `mirrorReportsDropped` being present in `metricsSnapshot()`.)
	 *
	 * The backing ring is fixed at 4,096 entries and drops oldest on overflow,
	 * counting every drop in `metricsSnapshot().mirrorReportsDropped`. So
	 * polling too slowly loses reports *visibly*, and a caller that never polls
	 * costs a constant rather than a growth path. `drained + mirrorReportsDropped`
	 * reconciles against the pacer's own `deferredFailures`.
	 *
	 * Omitting `max` (or passing `Infinity`) drains everything pending. Any
	 * other `max` is normalized, never rejected: fractions floor, `NaN` and
	 * values at or below zero read nothing, and values above the ring's 4,096
	 * entries are clamped. Native-only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	readMirrorReports(max?: number): readonly MirrorReport[];
	close(): Promise<void>;
	metricsSnapshot(): MetricsSnapshot;
}
