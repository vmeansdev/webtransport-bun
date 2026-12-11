import type { QuicLbOptions } from "../options/quic-lb.js";
import type {
	RateLimitOptions,
	WebTransportCongestionControl,
} from "../../shared/types.js";
import type {
	EgressPacerOptions,
	LimitsOptions,
	LogEvent,
} from "./types-limits.js";
import type { ServerSession } from "./types-session.js";
import type { ServerTlsOptions } from "./types-tls.js";

/** Options for {@link createServer}. Limits/rateLimits merge with defaults. */
export type ServerOptions = {
	/**
	 * IP address to bind: an IPv4 or IPv6 literal (IPv6 brackets optional).
	 * `"::"` binds every interface for both IPv4 and IPv6, so a client dialing
	 * `localhost` reaches it whichever family the name resolves to first.
	 * Hostnames, `"localhost"` included, throw `E_INVALID_ARGUMENT`.
	 * @default "0.0.0.0"
	 */
	host?: string;
	port: number;
	tls: ServerTlsOptions;
	limits?: Partial<LimitsOptions>;
	rateLimits?: Partial<RateLimitOptions>;

	/** Congestion controller for all server connections: cubic (default), BBR (throughput), or NewReno (low-latency). */
	congestionControl?: WebTransportCongestionControl;

	/**
	 * Accept QUIC 0-RTT session establishment from resuming clients.
	 * Off by default. When enabled, a returning client's CONNECT can arrive
	 * as replayable early data; such sessions report `has0Rtt` and resumption
	 * state is per-process (restarts/load balancing fall back to 1-RTT).
	 */
	enable0Rtt?: boolean;

	/**
	 * Deliver 0-RTT sessions to `onSession` before the handshake is confirmed.
	 * Off by default: session establishment is the replayable unit of 0-RTT,
	 * so by default `onSession` is deferred until the request is no longer
	 * replayable. Opt in only when the callback's pre-confirmation work is
	 * strictly idempotent; it can still gate side effects on
	 * `session.handshakeConfirmed`. Requires `enable0Rtt: true`; `true` without it
	 * throws `E_INVALID_ARGUMENT`.
	 */
	allowEarlySession?: boolean;

	/**
	 * Advertise a QPACK dynamic-table capacity (`SETTINGS_QPACK_MAX_TABLE_CAPACITY`)
	 * to peers, in bytes. `0` (the default) advertises no table and keeps header
	 * compression to the static table alone — unchanged wire behavior. A non-zero
	 * value both offers a table to the peer and bounds the table this endpoint will
	 * mirror; values above 65536 (64 KiB) are rejected. This is an interop/completeness
	 * setting, not a throughput one: WebTransport carries headers only on the
	 * CONNECT exchange. `SETTINGS_QPACK_BLOCKED_STREAMS` is always advertised as 0
	 * and is not configurable. Prefer {@link enableDynamicQpack} for the preset.
	 */
	qpackMaxTableCapacity?: number;

	/**
	 * Convenience preset for {@link qpackMaxTableCapacity}: `true` advertises a
	 * 4096-byte dynamic table (blocked-streams still 0). Off by default. An
	 * explicit `qpackMaxTableCapacity` takes precedence over this flag.
	 */
	enableDynamicQpack?: boolean;

	/**
	 * Set `SO_REUSEPORT` on the bind socket so several processes can listen on
	 * the same port. Off by default. Native backend only (the WASM backend has
	 * its own options type and no socket of its own), unix only — on a platform
	 * without `SO_REUSEPORT` this throws `E_UNSUPPORTED_ARGUMENT` rather than
	 * binding without it. Requires an explicit `port`; `port: 0` throws
	 * `E_INVALID_ARGUMENT` because each instance would get its own ephemeral
	 * port and share nothing.
	 *
	 * This is not a load-balancing answer on its own. Plain kernel steering
	 * hashes the 4-tuple, so a client's NAT rebind re-hashes to a different
	 * process and the session dies; and group membership changes re-hash the
	 * whole group, so restarting one instance re-steers flows that belonged to
	 * its siblings. Use it for eBPF-steered (`SK_REUSEPORT`) topologies, where
	 * steering follows the connection ID, and for benchmarks. See
	 * docs/OPERATIONS.md ("Multi-process binds (reusePort)").
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	reusePort?: boolean;

	/**
	 * Issue QUIC-LB connection IDs carrying this instance's server ID in the
	 * clear, so a CID-aware L4 or eBPF balancer can route by connection ID
	 * instead of by 4-tuple — which is what makes steering survive a client's
	 * NAT rebind. Absent (the default) leaves quinn's opaque 8-octet CIDs.
	 * Native backend only; the WASM backend has its own options type and issues
	 * no connection IDs of its own.
	 *
	 * The layout is the **keyless configuration** of
	 * draft-ietf-quic-load-balancers-21 (§5.3): a first octet of 3
	 * config-rotation bits plus 5 random bits, then `serverId`, then a
	 * cryptographically random nonce of `nonceLen` octets. Both lengths are part
	 * of the balancer's configuration and neither is encoded on the wire, which
	 * is why {@link QuicLbOptions.nonceLen} has no default.
	 *
	 * Two costs to weigh, both stated in docs/OPERATIONS.md ("QUIC-LB connection
	 * IDs (`quicLb`)"): the server ID is **cleartext**, so an observer can tell
	 * which backend serves a connection and link its migrations (§5.3 says so in
	 * those words); and the connection ID grows to `1 + serverId.length +
	 * nonceLen` octets — 11 for a typical configuration, 6 at minimum — against
	 * quinn's 8-octet default, on every short-header packet in both directions.
	 *
	 * Bounds, rejected here with `E_INVALID_ARGUMENT` before the addon is
	 * touched: `serverId.length >= 1`, `nonceLen >= 4`, their sum `<= 19`, and
	 * `configRotation` in 0–6 (7 is reserved for unroutable CIDs).
	 *
	 * @example
	 * ```ts
	 * createServer({
	 *   port: 4433,
	 *   quicLb: { serverId: new Uint8Array([0x00, 0x07]), nonceLen: 8 },
	 *   tls, onSession,
	 * });
	 * ```
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	quicLb?: QuicLbOptions;

	/**
	 * Wire this instance's bind socket into a CID-steered `SO_REUSEPORT` group:
	 * insert the socket at `key` in a pinned BPF `REUSEPORT_SOCKARRAY`
	 * (`sockArrayPinPath`), and — when `attachProgPinPath` is set — attach the
	 * pinned `sk_reuseport` steering program to the group (exactly one instance
	 * per group passes it; the program lives on the group afterwards and covers
	 * later joiners). `key` is this instance's slot index in the sockarray, not
	 * its QUIC-LB server id: it must equal the slot that the steering program's
	 * `slot_by_server_id` map assigns to this instance's `quicLb.serverId`
	 * (examples/quic-lb/attach.sh.example maps server ids 7, 8 and 9 to slots
	 * 0, 1 and 2). See examples/quic-lb for the program and the load recipe.
	 *
	 * Requires `reusePort: true` (there is no group to steer otherwise) and
	 * `quicLb` (without QUIC-LB CIDs every packet takes the hash fallback while
	 * the group looks steered) — both rejected with `E_INVALID_ARGUMENT`.
	 * Linux only (`E_UNSUPPORTED_ARGUMENT` elsewhere); typically needs
	 * `CAP_BPF` to open the pins. Fail-closed: any steering failure fails
	 * `createServer` rather than silently degrading to 4-tuple hashing. The
	 * kernel drops the sockarray entry when the socket closes; a fast
	 * close-and-rebind can transiently see the slot still occupied, which is
	 * retryable exactly like `AddrInUse`.
	 *
	 * @experimental QUIC-LB / multi-process steering surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	reusePortSteering?: {
		/** Absolute bpffs path of the pinned `REUSEPORT_SOCKARRAY`. */
		sockArrayPinPath: string;
		/** This instance's slot index in the sockarray (the value `slot_by_server_id` maps its server id to). */
		key: number;
		/** Absolute bpffs path of the pinned `sk_reuseport` program to attach. */
		attachProgPinPath?: string;
	};

	/**
	 * Turn on the native egress pacer that
	 * {@link WebTransportServer.sendDatagramMirrorPaced} schedules onto:
	 * `pps` datagrams per second, released in clumps of `clump` (1–64, default
	 * 32), admitting at most `queueMs` milliseconds of work at the configured
	 * rate (default 250). Absent (the default), the pacer stays off unless the
	 * `WEBTRANSPORT_PACER_PPS` environment variable (with
	 * `WEBTRANSPORT_PACER_CLUMP` / `WEBTRANSPORT_PACER_QUEUE_MS`) is set. That
	 * variable is kept as a documented fallback.
	 *
	 * The pacer is **process-wide**: one schedule and one thread per process.
	 * The first configuration a process resolves wins: this option on the
	 * first server that passes it, otherwise the environment on first use. A
	 * later server that asks for a different configuration fails with
	 * `E_INVALID_ARGUMENT`. Passing the identical configuration again is fine.
	 * Native backend only.
	 *
	 * @experimental Egress pacer surface; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	egressPacer?: EgressPacerOptions;

	/** Called on each accepted session (must not block; long work should be async) */
	onSession: (session: ServerSession) => void | Promise<void>;

	/** Optional logging hook */
	log?: (event: LogEvent) => void;

	/** Debug mode: enables detailed native diagnostics/log payloads (redaction off). */
	debug?: boolean;
};
