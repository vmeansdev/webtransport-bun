/**
 * A native server's W3C stream whose read or write fails because its session
 * is ending (E_SESSION_CLOSED, which the peer's WT_SESSION_GONE also reads
 * as) ends with the session: it sends no STOP_SENDING or RESET_STREAM and
 * keeps its handle until the session's end tears it down after the close.
 * Until 1.0.0 such a failure stopped and reset the stream with code 0 at once,
 * on the still-open connection. Driven on a recording stand-in handle, since
 * the wire cannot show a frame the peer ignores once its session ended.
 */

import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../../src/index.js";
import { createServerBidiWebStreams } from "../../../src/native/streams/web-streams-server-bidi.js";
import { createServerIncomingUniWebReadable } from "../../../src/native/streams/web-streams-server-uni.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

const WAIT_MS = 2000;

function recordingHandle(readCode: string, writeCode: string | null) {
	const readResult = nativeFailure(readCode);
	const writeResult = writeCode && nativeFailure(writeCode);
	const calls: string[] = [];
	const sends: string[] = [];
	const handle = {
		read: async () => readResult,
		readBatch: async () => readResult,
		write: async () => {
			sends.push("write");
			return writeResult;
		},
		finishWait: async () => {
			sends.push("close");
			return writeResult;
		},
		stopSending: (code: number) => void calls.push(`stop ${code}`),
		reset: (code: number) => void calls.push(`reset ${code}`),
		dispose: () => void calls.push("dispose"),
	};
	return { calls, handle, sends };
}

async function failure(p: Promise<unknown>) {
	try {
		await withTimeout(p, WAIT_MS, "settle");
	} catch (err) {
		const failure = err;
		expect(
			failure,
			"native server stream rejection must be typed",
		).toBeInstanceOf(WebTransportError);
		if ((failure as WebTransportError).code === "E_SESSION_CLOSED")
			expect(failure).toMatchObject({
				source: "session",
				streamErrorCode: null,
			});
		return (failure as WebTransportError).code;
	}
	return "resolved";
}

function closedLater() {
	let close!: () => void;
	const closed = new Promise<void>((r) => {
		close = r;
	});
	return { closed, close };
}

describe("a native server stream its session's end failed", () => {
	test("a bidi read sends nothing and the writable fails with it", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED", null);
		const disposed: unknown[] = [];
		const { resource, stream } = createServerBidiWebStreams(
			handle as never,
			(r) => disposed.push(r),
		);
		const reader = stream.readable.getReader();
		expect(await failure(readWithTimeout(reader, WAIT_MS, "read"))).toBe(
			"E_SESSION_CLOSED",
		);
		const writer = stream.writable.getWriter();
		expect(await failure(writer.write(Uint8Array.of(1)))).toBe(
			"E_SESSION_CLOSED",
		);
		expect(calls).toEqual([]);
		expect(disposed).toEqual([]);

		const { closed, close } = closedLater();
		resource.endWithSession(closed);
		await Bun.sleep(10);
		expect(calls).toEqual([]);
		close();
		await closed;
		await Bun.sleep(0);
		expect(calls).toEqual(["stop 0", "reset 0", "dispose"]);
		expect(disposed).toEqual([resource]);
		expect(disposed[0], "dispose the original resource exactly once").toBe(
			resource,
		);
	});

	test("a bidi write and a close send nothing", async () => {
		for (const how of ["write", "close"] as const) {
			const { calls, handle, sends } = recordingHandle("", "E_SESSION_CLOSED");
			handle.read = () => new Promise<never>(() => {});
			handle.readBatch = handle.read;
			const { stream } = createServerBidiWebStreams(handle as never, () => {});
			const writer = stream.writable.getWriter();
			const first =
				how === "write" ? writer.write(Uint8Array.of(1)) : writer.close();
			expect(await failure(first)).toBe("E_SESSION_CLOSED");
			expect(sends, "identify write versus finish independently").toEqual([
				how,
			]);
			expect(calls).toEqual([]);
		}
	});

	test("an incoming uni read sends nothing", async () => {
		const { calls, handle } = recordingHandle("E_SESSION_CLOSED", null);
		const { resource, readable } = createServerIncomingUniWebReadable(
			handle as never,
			() => {},
		);
		expect(
			await failure(readWithTimeout(readable.getReader(), WAIT_MS, "read")),
		).toBe("E_SESSION_CLOSED");
		expect(calls).toEqual([]);
		const { closed, close } = closedLater();
		resource.endWithSession(closed);
		await Bun.sleep(0);
		expect(calls, "uni handle remains live until wire close").toEqual([]);
		close();
		await closed;
		await Bun.sleep(0);
		expect(calls).toEqual(["stop 0", "dispose"]);
	});

	test("any other failure still stops and resets with code 0 at once", async () => {
		const { calls, handle } = recordingHandle("E_INTERNAL", null);
		const { stream } = createServerBidiWebStreams(handle as never, () => {});
		expect(
			await failure(
				readWithTimeout(stream.readable.getReader(), WAIT_MS, "read"),
			),
		).toBe("E_INTERNAL");
		expect(calls).toEqual(["stop 0", "reset 0", "dispose"]);
	});
});
