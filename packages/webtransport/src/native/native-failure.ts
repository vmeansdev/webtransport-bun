import { E_STREAM_RESET, WebTransportError } from "../shared/errors.js";
import type { ErrorCode } from "../shared/types.js";

/**
 * How the addon reports a failure: an `Error` whose properties say what went
 * wrong. Its message is for people. Stream calls resolve with it rather than
 * reject, because rejected async napi calls leak handle refs.
 */
export type NativeFailure = Error & {
	readonly code: string;
	/** The application code of the peer's RESET_STREAM or STOP_SENDING. */
	readonly streamErrorCode?: number;
	/** The peer has granted no credit for another stream. */
	readonly noPeerCredit?: true;
};

export function isNativeFailure(value: unknown): value is NativeFailure {
	return typeof (value as { code?: unknown } | null)?.code === "string";
}

/** A native call's value; throws the failure it resolved with instead. */
export function unwrapNative<T>(result: T | NativeFailure): T {
	if (isNativeFailure(result)) throw result;
	return result;
}

/** Throws the bare code a datagram send reports, if there is one. */
export function throwNativeCode(code: string | null | undefined): void {
	if (code != null) throw new WebTransportError(code as ErrorCode);
}

/**
 * Whether a failed read is the peer's RESET_STREAM, which ends only the
 * receive half of a bidirectional stream: the writable stays usable (W3C).
 */
export function isPeerStreamReset(err: unknown): boolean {
	const { code, streamErrorCode } = (err ?? {}) as Partial<NativeFailure>;
	return code === E_STREAM_RESET && typeof streamErrorCode === "number";
}
