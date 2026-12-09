import type { WebTransportCongestionControl } from "../../shared/types.js";
import type { W3CWrapOptions } from "../../shared/options/w3c-client-options.js";
import type { LimitsOptions, LogEvent } from "./types-limits.js";
import type { BufferSource } from "./types-session.js";

/** Options for `new WebTransport(url, options)`. */
export type WebTransportClientOptions = {
	/** When true, errors use browser-style DOMException names (NotSupportedError, etc.). Default false for backward compat. */
	strictW3CErrors?: boolean;
	serverCertificateHashes?: Array<{
		algorithm: "sha-256";
		value: BufferSource;
	}>;
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	/** Preference hint for congestion control. */
	congestionControl?: WebTransportCongestionControl;
	/** When "bytes", datagrams.readable is a ReadableByteStream with BYOB support; default uses normal ReadableStream. */
	datagramsReadableType?: "bytes" | "default";
	/** Bun backend extension */
	tls?: {
		insecureSkipVerify?: boolean;
		caPem?: string | Uint8Array;
		serverName?: string;
	};
	limits?: Partial<LimitsOptions>;
};

/**
 * Options of `new WebTransport(session, options)`: only what applies to a
 * facade over a session that is already connected. Connect-time options
 * (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`, `tls`, `limits`) are refused with
 * `E_INVALID_ARGUMENT`; pass them to {@link connect}.
 */
export type WebTransportWrapOptions = W3CWrapOptions;

// ---------------------------------------------------------------------------
// Client options (Node API)
// ---------------------------------------------------------------------------

/** Options for {@link connect} (Node client API). */
export type ClientOptions = {
	tls?: {
		caPem?: string | Uint8Array;
		serverName?: string;
		/** Dev only: skips server cert verification. Requires explicit `true`. Emits warning. Never use in production. */
		insecureSkipVerify?: boolean;
	};
	limits?: Partial<LimitsOptions>;
	/**
	 * Called with this connect's log events: a failed connect, a session the
	 * server refused or that idled out, a local stream-cap refusal, a
	 * backpressure timeout and the first stream released by garbage
	 * collection — each at most once per session (docs/SPEC.md, "Client log
	 * events"). Events are batched; a callback that throws is ignored. Without
	 * a callback no native log task exists.
	 */
	log?: (event: LogEvent) => void;
	/**
	 * Detailed log events: the full connect error and the server's
	 * `host:port`, and `sessionId`/`peerIp`/`peerPort` on session events.
	 * Default false: static text with a stable `E_*` code only.
	 */
	debug?: boolean;
	/** Cert pinning list; values are raw SHA-256 digests (BufferSource). */
	serverCertificateHashes?: Array<{
		algorithm: "sha-256";
		value: BufferSource;
	}>;
	/** Internal/advanced: congestion hint passed to native runtime. */
	congestionControl?: WebTransportCongestionControl;
	/** Enable connection pooling for compatible connects. */
	allowPooling?: boolean;
	/** Require unreliable (datagram) delivery; participates in pool compatibility. */
	requireUnreliable?: boolean;
	/** When true, errors use browser-style DOMException names. Default false. */
	strictW3CErrors?: boolean;
	/**
	 * Offer QUIC 0-RTT on reconnects to servers seen before by this process.
	 * Off by default. Requires the server to enable 0-RTT too; incompatible
	 * with `allowPooling`. Sessions report `has0Rtt`/`accepted0Rtt`.
	 */
	enable0Rtt?: boolean;
	/**
	 * Advertise a QPACK dynamic-table capacity (`SETTINGS_QPACK_MAX_TABLE_CAPACITY`)
	 * to the server, in bytes. `0` (the default) keeps header compression to the
	 * static table alone. Values above 65536 are rejected.
	 * `SETTINGS_QPACK_BLOCKED_STREAMS` is
	 * always 0 and not configurable. Interop/completeness, not throughput —
	 * WebTransport carries headers only on the CONNECT exchange. Prefer
	 * {@link enableDynamicQpack} for the preset.
	 */
	qpackMaxTableCapacity?: number;
	/**
	 * Convenience preset for {@link qpackMaxTableCapacity}: `true` advertises a
	 * 4096-byte dynamic table (blocked-streams still 0). Off by default. An
	 * explicit `qpackMaxTableCapacity` takes precedence.
	 */
	enableDynamicQpack?: boolean;
};
