import type { WebTransportCongestionControl } from "../types.js";

/**
 * The `congestionControl` values both engines take, on every entry point.
 * @internal
 */
export const CONGESTION_CONTROL_VALUES: ReadonlySet<unknown> =
	new Set<WebTransportCongestionControl>([
		"default",
		"throughput",
		"low-latency",
	]);

/**
 * `E_INVALID_ARGUMENT: ...` for a `congestionControl` that is neither omitted
 * nor one of {@link CONGESTION_CONTROL_VALUES}, else `null`. Callers throw it
 * with the error naming their entry point uses.
 * @internal
 */
export function congestionControlError(value: unknown): string | null {
	if (value === undefined || CONGESTION_CONTROL_VALUES.has(value)) return null;
	return `E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${String(value)}"`;
}
