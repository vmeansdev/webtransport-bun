import { describe, expect, it } from "bun:test";
import {
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	WebTransportError,
} from "../../../src/index.js";
import { __TESTING__ as INTERNAL_TESTING } from "../../../src/internal.js";
import { withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

describe("internal connect race handling", () => {
	it("times out and closes late session handle from native callback", async () => {
		let closeCalls = 0;
		const fakeNative = {
			connect: (
				_url: string,
				_optsJson: string,
				_onClosed: (events: any[]) => void,
				cb: (err: any, handleId?: string) => void,
			) => {
				setTimeout(() => cb(null, "h1"), 20);
			},
			takeClientSession: (_id: string) => ({
				id: "h1",
				close: () => {
					closeCalls++;
				},
			}),
		};

		let err: unknown;
		try {
			await INTERNAL_TESTING.connectWithNativeForTests(
				fakeNative,
				"https://127.0.0.1:1",
				"{}",
				5,
			);
		} catch (e) {
			err = e;
		}
		expect(err).toBeInstanceOf(WebTransportError);
		expect((err as WebTransportError).code).toBe(E_HANDSHAKE_TIMEOUT);

		await Bun.sleep(40);
		expect(closeCalls).toBe(1);
	});

	it("clears timeout timer on successful connect", async () => {
		let cleared = false;
		let timerFired = false;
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

		const setTimer = (cb: () => void, ms: number) => {
			const h = { cancelled: false };
			setTimeout(() => {
				if (!h.cancelled) {
					timerFired = true;
					cb();
				}
			}, ms);
			return h;
		};
		const clearTimer = (h: { cancelled: boolean }) => {
			h.cancelled = true;
			cleared = true;
		};

		const session = await INTERNAL_TESTING.connectWithNativeForTests(
			fakeNative,
			"https://127.0.0.1:1",
			"{}",
			25,
			false,
			5000,
			setTimer,
			clearTimer,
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
		expect(cleared).toBe(true);

		await Bun.sleep(40);
		expect(timerFired).toBe(false);
	});

	it("logs warning when late-timeout orphan cleanup close throws", async () => {
		const warn = console.warn;
		const seen: string[] = [];
		console.warn = (...args: unknown[]) => {
			seen.push(args.map(String).join(" "));
		};
		try {
			const fakeNative = {
				connect: (
					_url: string,
					_optsJson: string,
					_onClosed: (events: any[]) => void,
					cb: (err: any, handleId?: string) => void,
				) => {
					setTimeout(() => cb(null, "late"), 20);
				},
				takeClientSession: (_id: string) => ({
					id: "late",
					close: () => {
						throw new Error("close-fail");
					},
				}),
			};

			await expect(
				INTERNAL_TESTING.connectWithNativeForTests(
					fakeNative,
					"https://127.0.0.1:1",
					"{}",
					5,
				),
			).rejects.toMatchObject({ code: E_HANDSHAKE_TIMEOUT });
			await Bun.sleep(40);
		} finally {
			console.warn = warn;
		}

		expect(
			seen.some((s) =>
				s.includes("late connect orphan cleanup failed: close-fail"),
			),
		).toBe(true);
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
				1000,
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
	const cleared: number[] = [];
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
		40,
		false,
		5000,
		() => 17,
		(id: number) => cleared.push(id),
	);
	await expect(
		withTimeout(pending, 500, "first failure"),
	).rejects.toMatchObject({ code: E_INTERNAL });
	expect(cleared).toEqual([17]);
});
