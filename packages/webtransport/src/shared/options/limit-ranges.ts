/**
 * The accepted range of every integer `limits` field, shared by both engines
 * so their ranges cannot drift apart. Pure: loads no addon and no `node:`
 * module. The native parser mirrors it (`crates/native/src/limits.rs`), except
 * for `streamIdleWarningMs`, which only the TypeScript layer reads.
 */

/**
 * quinn allocates per permitted remote stream when a connection is created, so
 * an unbounded per-session cap costs O(limit) time and memory per connection.
 */
export const MAX_STREAMS_PER_SESSION = 65_536;

/** JS timers take a signed 32-bit delay and fire after 1 ms above it. */
export const MAX_TIMER_MS = 2_147_483_647;

/**
 * The smallest accepted value of every integer `limits` field (the QUIC
 * windows are checked separately). Anything lower, negative or fractional is
 * rejected rather than clamped, so the value in force is the value asked for.
 */
export const LIMIT_FLOORS: Readonly<Record<string, number>> = Object.freeze({
	maxSessions: 1,
	maxHandshakesInFlight: 1,
	maxStreamsPerSessionBidi: 0,
	maxStreamsPerSessionUni: 0,
	maxStreamsGlobal: 0,
	maxDatagramSize: 1,
	maxQueuedBytesGlobal: 0,
	maxQueuedBytesPerSession: 0,
	maxQueuedBytesPerStream: 0,
	backpressureTimeoutMs: 100,
	handshakeTimeoutMs: 100,
	idleTimeoutMs: 1000,
	keepAliveIntervalMs: 0,
	streamIdleWarningMs: 0,
});

/** Largest accepted value of a bounded `limits` field. */
export const LIMIT_CEILINGS: Readonly<Record<string, number>> = Object.freeze({
	maxStreamsPerSessionBidi: MAX_STREAMS_PER_SESSION,
	maxStreamsPerSessionUni: MAX_STREAMS_PER_SESSION,
	backpressureTimeoutMs: MAX_TIMER_MS,
	handshakeTimeoutMs: MAX_TIMER_MS,
	idleTimeoutMs: MAX_TIMER_MS,
	keepAliveIntervalMs: MAX_TIMER_MS,
	streamIdleWarningMs: MAX_TIMER_MS,
});

/**
 * Why `value` is not an accepted `<field>.<key>`, as the detail that follows
 * `E_INVALID_ARGUMENT: `, or `null` when it is. `undefined` (the default) is
 * accepted.
 */
export function limitRangeError(
	key: string,
	value: unknown,
	field = "limits",
): string | null {
	if (value === undefined) return null;
	if (typeof value !== "number" || !Number.isFinite(value)) {
		return `${field}.${key} must be a finite number, got ${String(value)}`;
	}
	const floor = LIMIT_FLOORS[key] ?? 0;
	if (!Number.isSafeInteger(value) || value < floor) {
		return `${field}.${key} must be an integer >= ${floor}, got ${value}`;
	}
	const ceiling = LIMIT_CEILINGS[key];
	if (ceiling !== undefined && value > ceiling) {
		return `${field}.${key} must be <= ${ceiling}, got ${value}`;
	}
	return null;
}
