import { teardownStreamErrorCode } from "../../shared/errors.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import {
	type DirectReadMapping,
	endsWithSession,
	normalizeError,
	sessionClosedError,
} from "./stream-common.js";
import { isPeerStreamReset } from "../native-failure.js";

/** The parts of a `BidiStream` its direct web readable drives. */
export type BidiDirectReadHost = {
	/** The live handle, or null once destroyed or the session ended. */
	handle(): unknown;
	sessionEnded(): boolean;
	readStarted(): void;
	readableEnded(): void;
	/** A read failed for good: remember why (later writes fail with it). */
	readFailed(err: Error): void;
	/** A read found the session ending: the stream ends with it. */
	endWithSession(): void;
	stopSending(code: number): void;
	destroyed(): boolean;
	destroy(): void;
};

/**
 * Hand a bidi stream's receive half to a direct web readable. EOF frees the
 * handle once the writable has finished too, and so does the peer's
 * RESET_STREAM, which ends only the receive half (W3C); the writable stays
 * usable. A read the session's end failed ends the stream with its session,
 * which sends nothing for it; any other failed read destroys the stream and
 * so aborts both halves, and later writes fail with the read error (it is not
 * re-emitted as a Node "error" event: the web stream carries it, as the async
 * iterator's listener used to absorb it). A cancel sends STOP_SENDING and,
 * unless the mapping asks for a full destroy, ends only the receive half: the
 * handle is freed when the writable finishes. The Node adapter this replaces
 * meant the same (`destroyOnReadableCancel = false`) but did not deliver it —
 * its async iterator's `return()` destroyed the duplex anyway, so a cancelled
 * readable took the writable with it.
 */
export function bidiDirectReadOwner(
	host: BidiDirectReadHost,
	mapping: DirectReadMapping,
): NativeReadableOwner {
	return {
		current: () => host.handle() as ReturnType<NativeReadableOwner["current"]>,
		releasedError: () =>
			host.sessionEnded() ? mapping.toError(sessionClosedError()) : undefined,
		onRead: () => host.readStarted(),
		onEnd: () => host.readableEnded(),
		onError: (err) => {
			const mapped = mapping.toError(err);
			if (isPeerStreamReset(err)) {
				host.readableEnded();
				return mapped;
			}
			host.readFailed(normalizeError(mapped));
			if (endsWithSession(err)) host.endWithSession();
			else host.destroy();
			return mapped;
		},
		onCancel: (reason) => {
			const { code, error } = teardownStreamErrorCode(reason);
			host.stopSending(code);
			if (mapping.destroyOnCancel) {
				if (!host.destroyed()) host.destroy();
			} else {
				host.readableEnded();
			}
			if (error) throw error;
		},
	};
}
