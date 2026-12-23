import { describe, expect, it } from "bun:test";
import { E_INTERNAL, WebTransportError } from "../../../src/index.js";
import { __TESTING__ as INTERNAL_TESTING } from "../../../src/internal.js";
import { withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

describe("internal connect race handling", () => {
	it("takes the session once and reports the close that follows the connect", async () => {
		const taken: string[] = [];
		const closes: unknown[][] = [];
		const fakeNative = {
			connect: (
				_url: string,
				_optsJson: string,
				onClosed: (events: any[]) => void,
				cb: (err: any, handleId?: string) => void,
			) => {
				cb(null, "ok");
				onClosed([
					{ name: "session_closed", id: "ok", code: 9, reason: "peer" },
				]);
			},
			takeClientSession: (id: string) => {
				taken.push(id);
				return {
					id: "ok",
					peerIp: "127.0.0.1",
					peerPort: 4433,
					close: (...args: unknown[]) => {
						closes.push(args);
					},
				};
			},
		};

		const session = await INTERNAL_TESTING.connectWithNativeForTests(
			fakeNative,
			"https://127.0.0.1:1",
			"{}",
		);
		expect(taken).toEqual(["ok"]);
		expect(session.id).toBe("ok");
		expect(session.peer).toEqual({ ip: "127.0.0.1", port: 4433 });
		expect(
			await withTimeout(session.closed, 1000, "native close event"),
		).toEqual({
			code: 9,
			reason: "peer",
		});
		expect(closes).toEqual([]);
	});

	// The addon keeps an established session's handle until JavaScript takes
	// it, closed or not, so a connect that succeeded with no handle to take is
	// an internal fault, not a session that closed during the connect.
	const vanishedHandleNative = (closeEvent?: {
		code: number;
		reason: string;
	}) => ({
		connect: (
			_url: string,
			_optsJson: string,
			onClosed: (events: any[]) => void,
			cb: (err: any, handleId?: string) => void,
		) => {
			if (closeEvent)
				onClosed([{ name: "session_closed", id: "gone", ...closeEvent }]);
			cb(null, "gone");
		},
		takeClientSession: (_id: string) => null,
	});

	async function connectError(fakeNative: unknown): Promise<WebTransportError> {
		try {
			await INTERNAL_TESTING.connectWithNativeForTests(
				fakeNative as any,
				"https://127.0.0.1:1",
				"{}",
			);
		} catch (e) {
			expect(e).toBeInstanceOf(WebTransportError);
			return e as WebTransportError;
		}
		throw new Error("connect unexpectedly resolved");
	}

	it("reports a connect with no handle to take as E_INTERNAL, close event or not", async () => {
		for (const close of [
			undefined,
			{ code: 3992, reason: "E_LIMIT_EXCEEDED" },
		]) {
			const err = await connectError(vanishedHandleNative(close));
			expect(err.code).toBe(E_INTERNAL);
		}
	});

	it("reports a connect callback without a handle id as E_INTERNAL", async () => {
		const err = await connectError({
			connect: (
				_url: string,
				_optsJson: string,
				_onClosed: unknown,
				cb: (err: any, handleId?: string) => void,
			) => cb(null, undefined),
			takeClientSession: () => null,
		});
		expect(err.code).toBe(E_INTERNAL);
	});
});

it("the first connect error settles once even if the native callback repeats", async () => {
	const native = {
		connect: (
			_url: string,
			_opts: string,
			_closed: unknown,
			cb: (err: Error) => void,
		) => {
			cb(nativeFailure("E_INTERNAL: original"));
			cb(nativeFailure("E_TLS: late"));
		},
		takeClientSession: () => {
			throw new Error("failed connect must not take a session");
		},
	};
	const pending = INTERNAL_TESTING.connectWithNativeForTests(
		native,
		"https://127.0.0.1:1",
		"{}",
	);
	await expect(
		withTimeout(pending, 500, "first failure"),
	).rejects.toMatchObject({ code: E_INTERNAL });
});
