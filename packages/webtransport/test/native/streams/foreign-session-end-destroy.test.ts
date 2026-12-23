/**
 * A Node stream ends with its session (no STOP_SENDING or RESET_STREAM asked
 * for; the addon releases the handle once the connection is gone) only when
 * its own session ended or its own native read, write or finish failed with
 * E_SESSION_CLOSED. An E_SESSION_CLOSED handed to destroy() from elsewhere,
 * as `pipeline()` does with another session's error, aborts the stream like
 * any other error. Driven on recording handles: the wire cannot tell a
 * STOP_SENDING sent now from one the collector sends later.
 */
import { describe, expect, test } from "bun:test";
import {
	BidiStream,
	RecvStream,
	SendStream,
} from "../../../src/native/streams/streams.js";
import {
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../../src/shared/errors.js";
import type { ErrorCode } from "../../../src/shared/types.js";
import { withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

const WAIT_MS = 2000;

function recordingHandle(failure?: string) {
	const result = failure ? nativeFailure(failure) : null;
	const calls: string[] = [];
	const handle = {
		read: async () => result,
		write: async () => result,
		finishWait: async () => result,
		stopSending: (code: number) => void calls.push(`stop ${code}`),
		reset: (code: number) => void calls.push(`reset ${code}`),
		dispose: () => void calls.push("dispose"),
	};
	return { calls, handle };
}

const foreign = () => new WebTransportError(E_SESSION_CLOSED as ErrorCode);

function closed(stream: NodeJS.EventEmitter) {
	return withTimeout(
		new Promise<void>((resolve) => stream.once("close", () => resolve())),
		WAIT_MS,
		"close",
	);
}

describe("a Node stream destroyed with another session's E_SESSION_CLOSED", () => {
	test("a send stream resets and disposes its handle", async () => {
		const { calls, handle } = recordingHandle();
		const stream = new SendStream({ handleId: 1, nativeHandle: handle });
		stream.on("error", () => {});
		stream.destroy(foreign());
		await closed(stream);
		expect(calls).toEqual(["reset 0", "dispose"]);
	});

	test("a receive stream stops sending and disposes its handle", async () => {
		const { calls, handle } = recordingHandle();
		const stream = new RecvStream({ handleId: 2, nativeHandle: handle });
		stream.on("error", () => {});
		stream.destroy(foreign());
		await closed(stream);
		expect(calls).toEqual(["stop 0", "dispose"]);
	});

	test("a bidi stream stops, resets and disposes its handle", async () => {
		const { calls, handle } = recordingHandle();
		const stream = new BidiStream({ handleId: 3, nativeHandle: handle });
		stream.on("error", () => {});
		stream.destroy(foreign());
		await closed(stream);
		expect(calls).toEqual(["stop 0", "reset 0", "dispose"]);
	});
});

describe("a Node stream whose own native call failed with E_SESSION_CLOSED", () => {
	test("a send stream whose write failed asks nothing of the peer", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED");
		const stream = new SendStream({ handleId: 4, nativeHandle: handle });
		stream.on("error", () => {});
		const done = closed(stream);
		stream.write(Uint8Array.of(1));
		await done;
		expect((stream.errored as { code?: string })?.code).toBe(E_SESSION_CLOSED);
		expect(calls).toEqual(["dispose"]);
	});

	test("a receive stream whose read failed asks nothing of the peer", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED");
		const stream = new RecvStream({ handleId: 5, nativeHandle: handle });
		stream.on("error", () => {});
		const done = closed(stream);
		stream.resume();
		await done;
		expect((stream.errored as { code?: string })?.code).toBe(E_SESSION_CLOSED);
		expect(calls).toEqual(["dispose"]);
	});

	test("a bidi stream whose read failed asks nothing of the peer", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED");
		const stream = new BidiStream({ handleId: 6, nativeHandle: handle });
		stream.on("error", () => {});
		const done = closed(stream);
		stream.resume();
		await done;
		expect((stream.errored as { code?: string })?.code).toBe(E_SESSION_CLOSED);
		expect(calls).toEqual(["dispose"]);
	});

	test("a bidi stream whose write failed asks nothing of the peer", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED");
		const stream = new BidiStream({ handleId: 7, nativeHandle: handle });
		stream.on("error", () => {});
		const done = closed(stream);
		stream.write(Uint8Array.of(1));
		await done;
		expect((stream.errored as { code?: string })?.code).toBe(E_SESSION_CLOSED);
		expect(calls).toEqual(["dispose"]);
	});
});
