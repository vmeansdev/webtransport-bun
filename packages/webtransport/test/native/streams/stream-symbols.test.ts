import { describe, expect, it } from "bun:test";
import { Readable } from "node:stream";
import { bidiDirectReadOwner } from "../../../src/native/streams/stream-bidi-direct-read.js";
import {
	WT_DIRECT_READ_OWNER,
	WT_SESSION_END,
	WT_WRITE_ERROR,
} from "../../../src/native/streams/stream-common.js";
import {
	BidiStream,
	RecvStream,
	SendStream,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../../src/native/streams/streams.js";
import { withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

describe("WT stream symbols", () => {
	it("WT_RESET on BidiStream calls native reset and destroys stream", () => {
		const calls: number[] = [];
		const stops: number[] = [];
		const native = {
			reset: (code: number) => calls.push(code),
			stopSending: (code: number) => stops.push(code),
			read: async () => null,
			write: async (_chunk: Buffer) => {},
			finish: () => {},
		};
		const stream = new BidiStream({ handleId: 1, nativeHandle: native });
		stream[WT_RESET](42);
		expect(calls).toEqual([42]);
		expect(stops).toEqual([42]);
		expect(stream.destroyed).toBe(true);
	});

	it("WT_STOP_SENDING on BidiStream calls native stopSending", () => {
		const stops: number[] = [];
		const resets: number[] = [];
		const native = {
			reset: (code: number) => resets.push(code),
			stopSending: (code: number) => stops.push(code),
			read: async () => null,
			write: async (_chunk: Buffer) => {},
			finish: () => {},
		};
		const stream = new BidiStream({ handleId: 2, nativeHandle: native });
		stream[WT_STOP_SENDING](9);
		expect(stops).toEqual([9]);
		expect(resets).toEqual([]);
		expect(stream.destroyed).toBe(false);
		stream.destroy();
	});

	it("WT_RESET on SendStream calls native reset and destroys stream", () => {
		const calls: number[] = [];
		const native = {
			reset: (code: number) => calls.push(code),
			write: async (_chunk: Buffer) => {},
			finish: () => {},
		};
		const stream = new SendStream({ handleId: 3, nativeHandle: native });
		stream[WT_RESET](77);
		expect(calls).toEqual([77]);
		expect(stream.destroyed).toBe(true);
	});

	it("WT_STOP_SENDING on RecvStream calls native stopSending", () => {
		const calls: number[] = [];
		const native = {
			stopSending: (code: number) => calls.push(code),
			read: async () => null,
		};
		const stream = new RecvStream({ handleId: 4, nativeHandle: native });
		stream[WT_STOP_SENDING](88);
		expect(calls).toEqual([88]);
	});

	it("destroy without completed halves aborts the native bidi handle", () => {
		const bidiCalls: number[] = [];
		const bidiStopCalls: number[] = [];
		const sendCalls: number[] = [];
		const recvCalls: number[] = [];
		const bidi = new BidiStream({
			handleId: 10,
			nativeHandle: {
				reset: (code: number) => bidiCalls.push(code),
				stopSending: (code: number) => bidiStopCalls.push(code),
				read: async () => null,
				write: async (_chunk: Buffer) => {},
				finish: () => {},
			},
		});
		const send = new SendStream({
			handleId: 11,
			nativeHandle: {
				reset: (code: number) => sendCalls.push(code),
				write: async (_chunk: Buffer) => {},
				finish: () => {},
			},
		});
		const recv = new RecvStream({
			handleId: 12,
			nativeHandle: {
				stopSending: (code: number) => recvCalls.push(code),
				read: async () => null,
			},
		});
		bidi.destroy();
		send.destroy();
		recv.destroy();
		expect(bidiCalls).toEqual([0]);
		expect(bidiStopCalls).toEqual([0]);
		expect(sendCalls).toEqual([]);
		expect(recvCalls).toEqual([]);
	});

	it("clean completion of both halves emits no reset/stopSending control frames", async () => {
		const resetCalls: number[] = [];
		const stopCalls: number[] = [];
		let disposed = 0;
		const bidi = new BidiStream({
			handleId: 17,
			nativeHandle: {
				reset: (code: number) => resetCalls.push(code),
				stopSending: (code: number) => stopCalls.push(code),
				read: async () => null,
				write: async (_chunk: Buffer) => {},
				finish: () => {},
				dispose: () => {
					disposed++;
				},
			},
		});
		const closed = new Promise<void>((resolve) => bidi.once("close", resolve));
		bidi.resume();
		bidi.end();
		await withTimeout(closed, 5000, "clean bidi close");
		expect(resetCalls).toEqual([]);
		expect(stopCalls).toEqual([]);
		expect(disposed).toBe(1);
	});

	it("destroy releases native stream resources before wrapper finalization", () => {
		const disposed: string[] = [];
		const bidi = new BidiStream({
			handleId: 14,
			nativeHandle: {
				reset: () => {},
				stopSending: () => {},
				read: async () => null,
				write: async () => {},
				finish: () => {},
				dispose: () => disposed.push("bidi"),
			},
		});
		const send = new SendStream({
			handleId: 15,
			nativeHandle: {
				reset: () => {},
				write: async () => {},
				finish: () => {},
				dispose: () => disposed.push("send"),
			},
		});
		const recv = new RecvStream({
			handleId: 16,
			nativeHandle: {
				stopSending: () => {},
				read: async () => null,
				dispose: () => disposed.push("recv"),
			},
		});

		bidi.destroy();
		send.destroy();
		recv.destroy();

		expect(disposed.sort()).toEqual(["bidi", "recv", "send"]);
	});
	it("destroy(error) without external error listener logs fallback warning", async () => {
		const stream = new BidiStream({
			handleId: 13,
			nativeHandle: {
				reset: (_code: number) => {},
				stopSending: (_code: number) => {},
				read: async () => null,
				write: async (_chunk: Buffer) => {},
				finish: () => {},
			},
		});
		const warn = console.warn;
		const seen: string[] = [];
		console.warn = (...args: unknown[]) => {
			seen.push(args.map(String).join(" "));
		};
		try {
			stream.destroy(new Error("boom"));
			await Bun.sleep(0);
		} finally {
			console.warn = warn;
		}
		expect(stream.destroyed).toBe(true);
		const suppressed =
			process.env.WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS === "1";
		expect(
			seen.some((s) => s.includes("unhandled bidi stream error: boom")),
		).toBe(!suppressed);
	});

	it("BidiStream destroy(error) logs warning when native reset throws", () => {
		const native = {
			reset: (_code: number) => {
				throw new Error("reset-fail");
			},
			stopSending: (_code: number) => {},
			read: async () => null,
			write: async (_chunk: Buffer) => {},
			finish: () => {},
		};
		const stream = new BidiStream({ handleId: 5, nativeHandle: native });
		stream.on("error", () => {});
		const warn = console.warn;
		const seen: string[] = [];
		console.warn = (...args: unknown[]) => {
			seen.push(args.map(String).join(" "));
		};
		try {
			stream.destroy(new Error("boom"));
		} finally {
			console.warn = warn;
		}
		expect(
			seen.some((s) =>
				s.includes("bidi stream reset on destroy failed: reset-fail"),
			),
		).toBe(true);
	});

	it("SendStream destroy(error) logs warning when native reset throws", () => {
		const native = {
			reset: (_code: number) => {
				throw new Error("reset-fail");
			},
			write: async (_chunk: Buffer) => {},
			finish: () => {},
		};
		const stream = new SendStream({ handleId: 6, nativeHandle: native });
		stream.on("error", () => {});
		const warn = console.warn;
		const seen: string[] = [];
		console.warn = (...args: unknown[]) => {
			seen.push(args.map(String).join(" "));
		};
		try {
			stream.destroy(new Error("boom"));
		} finally {
			console.warn = warn;
		}
		expect(
			seen.some((s) =>
				s.includes(
					"unidirectional send stream reset on destroy failed: reset-fail",
				),
			),
		).toBe(true);
	});

	it("RecvStream destroy(error) logs warning when native stopSending throws", () => {
		const native = {
			stopSending: (_code: number) => {
				throw new Error("stop-fail");
			},
			read: async () => null,
		};
		const stream = new RecvStream({ handleId: 7, nativeHandle: native });
		stream.on("error", () => {});
		const warn = console.warn;
		const seen: string[] = [];
		console.warn = (...args: unknown[]) => {
			seen.push(args.map(String).join(" "));
		};
		try {
			stream.destroy(new Error("boom"));
		} finally {
			console.warn = warn;
		}
		expect(
			seen.some((s) =>
				s.includes(
					"unidirectional recv stream stopSending on destroy failed: stop-fail",
				),
			),
		).toBe(true);
	});
});

describe("direct owners and native sinks", () => {
	for (const kind of ["uni", "bidi"] as const) {
		it(`forwards ${kind} sink options and relinquishes the buffer once`, async () => {
			const calls: string[] = [];
			const native = {
				read: async () => null,
				write: async () => {},
				finish() {},
				openReadSink(_: Uint8Array, opts: { dataCapacity: number }) {
					calls.push("open:" + opts.dataCapacity);
					return {
						dataCapacity: opts.dataCapacity,
						flags: 0,
						monotonicAnchorUs: 0,
						wallAnchorUs: 0,
					};
				},
				sinkCloseBegin() {
					calls.push("begin");
				},
				async sinkWaitExit() {
					calls.push("exit");
				},
				sinkReleaseBuffer() {
					calls.push("release");
					return true;
				},
			};
			const stream =
				kind === "uni"
					? new RecvStream({ handleId: 1, nativeHandle: native })
					: new BidiStream({ handleId: 2, nativeHandle: native });
			try {
				const sink = stream.openReadSink({ ringBytes: 65536 });
				await sink.close();
				await sink.close();
				expect(calls).toEqual(["open:65536", "begin", "exit", "release"]);
			} finally {
				stream.destroy();
			}
		});
		it(`invalidates a retained ${kind} owner on session close`, async () => {
			const native = {
				read: async () => null,
				write: async () => {},
				finish() {},
			};
			const stream =
				kind === "uni"
					? new RecvStream({ handleId: 1, nativeHandle: native })
					: new BidiStream({ handleId: 2, nativeHandle: native });
			const owner = stream[WT_DIRECT_READ_OWNER]({
				toError: (e) => e,
				destroyOnCancel: kind === "uni",
			})!;
			expect(owner.current()).toBe(native);
			if (stream instanceof BidiStream)
				expect(stream[WT_WRITE_ERROR]()).toBeNull();
			await stream[WT_SESSION_END]();
			expect(owner.current()).toBeNull();
			expect(owner.releasedError?.()).toMatchObject({
				code: "E_SESSION_CLOSED",
			});
			if (stream instanceof BidiStream)
				expect(stream[WT_WRITE_ERROR]()).toMatchObject({
					code: "E_SESSION_CLOSED",
				});
			stream.destroy();
		});
	}
	it("preserves the read failure when stop and disposal both fail", () => {
		const calls: string[] = [];
		const native = {
			read: async () => null,
			stopSending(code?: number) {
				calls.push("stop:" + code);
				throw Error("closed");
			},
			dispose() {
				calls.push("dispose");
				throw Error("gone");
			},
		};
		const stream = new RecvStream({ handleId: 3, nativeHandle: native });
		const owner = stream[WT_DIRECT_READ_OWNER]({
			toError: (e) => e,
			destroyOnCancel: true,
		})!;
		const error = new Error("read failure");
		expect(owner.onError(error)).toBe(error);
		expect(stream.destroyed).toBe(true);
		expect(calls).toEqual(["stop:0", "dispose"]);
	});
});

it("a retained send-only wrapper reports session termination before the next write", () => {
	const stream = new SendStream({
		handleId: 4,
		nativeHandle: { write: async () => {}, finish() {} },
	});
	expect(stream[WT_WRITE_ERROR]()).toBeNull();
	stream[WT_SESSION_END]();
	expect(stream[WT_WRITE_ERROR]()).toMatchObject({ code: "E_SESSION_CLOSED" });
	stream.destroy();
});

it("direct cancel follows the selected ownership policy without repeating destruction", () => {
	for (const destroyOnCancel of [false, true]) {
		for (const destroyed of [false, true]) {
			const events: string[] = [];
			const unexpected = () => {
				throw Error("unexpected read transition");
			};
			const owner = bidiDirectReadOwner(
				{
					handle: () => null,
					sessionEnded: () => false,
					readStarted: unexpected,
					readableEnded: () => events.push("read end"),
					readFailed: unexpected,
					endWithSession: unexpected,
					stopSending: (code) => events.push("stop:" + code),
					destroyed: () => destroyed,
					destroy: () => events.push("destroy"),
				},
				{ toError: (e) => e, destroyOnCancel },
			);
			owner.onCancel({ streamErrorCode: 17 });
			expect(events).toEqual(
				!destroyOnCancel
					? ["stop:17", "read end"]
					: destroyed
						? ["stop:17"]
						: ["stop:17", "destroy"],
			);
		}
	}
});

it("the facade half-close policy leaves the native send half usable", async () => {
	const events: string[] = [];
	const stream = new BidiStream({
		handleId: 5,
		nativeHandle: {
			read: async () => null,
			write: async (chunk: Buffer) => {
				events.push("write:" + chunk[0]);
			},
			finish() {},
			stopSending: (code: number) => events.push("stop:" + code),
		},
	});
	const owner = stream[WT_DIRECT_READ_OWNER]({
		toError: (e) => e,
		destroyOnCancel: false,
	})!;
	try {
		owner.onCancel({ streamErrorCode: 17 });
		expect(stream.destroyed).toBe(false);
		await withTimeout(
			new Promise<void>((resolve, reject) =>
				stream.write(Buffer.of(9), (err) => (err ? reject(err) : resolve())),
			),
			1000,
			"write after cancel",
		);
		expect(events).toEqual(["stop:17", "write:9"]);
	} finally {
		stream.destroy();
	}
});

it("direct read failures distinguish peer reset, session end and local failure", () => {
	for (const [text, expected, streamErrorCode] of [
		["E_STREAM_RESET: stream reset by peer (code 7)", ["read end"], 7],
		["E_SESSION_CLOSED: peer closed", ["failed", "session end"]],
		["E_INTERNAL: receive failed", ["failed", "destroy"]],
	] as const) {
		const events: string[] = [];
		const owner = bidiDirectReadOwner(
			{
				handle: () => null,
				sessionEnded: () => false,
				readStarted: () => {},
				readableEnded: () => events.push("read end"),
				readFailed: () => events.push("failed"),
				endWithSession: () => events.push("session end"),
				stopSending: () => {},
				destroyed: () => false,
				destroy: () => events.push("destroy"),
			},
			{ toError: (err) => err, destroyOnCancel: false },
		);
		const error = nativeFailure(
			text,
			streamErrorCode === undefined ? {} : { streamErrorCode },
		);
		expect(owner.onError(error)).toBe(error);
		expect(events).toEqual([...expected]);
	}
});

for (const kind of ["uni", "bidi"])
	for (const mode of ["inherited", "encoded", "locked"]) {
		it(`${kind} discards unread bytes and FIN without publishing data (${mode})`, async () => {
			const options = {
				handleId: 71,
				nativeHandle: { read: async () => null },
			};
			const stream =
				kind === "uni" ? new RecvStream(options) : new BidiStream(options);
			const events: string[] = [];
			const closed = Promise.withResolvers<void>();
			stream.pause();
			if (mode === "encoded") stream.setEncoding("utf8");
			if (mode !== "inherited")
				Object.defineProperty(stream, "emit", {
					value: stream.emit.bind(stream),
					configurable: mode !== "locked",
				});
			const before = Object.getOwnPropertyDescriptor(stream, "emit");
			stream.on("data", () => events.push("data"));
			stream.once("data", () => events.push("once"));
			stream.on("end", () => events.push("end"));
			stream.on("error", (error) =>
				events.push((error as Error & { code: string }).code),
			);
			stream.on("close", () => {
				events.push("close");
				closed.resolve();
			});
			const listeners = stream.rawListeners("data");
			stream.push(Buffer.from("hé"));
			stream.push(Buffer.from("llo"));
			stream.push(null);
			expect(stream.readableLength).toBe(mode === "encoded" ? 5 : 6);
			stream[WT_SESSION_END]();
			stream[WT_SESSION_END]();
			expect(stream.readableLength).toBe(0);
			// Inspect the synchronous Node buffer directly, even after destroy.
			expect(Readable.prototype.read.call(stream, 1)).toBeNull();
			expect(Object.getOwnPropertyDescriptor(stream, "emit")).toEqual(before);
			expect(stream.rawListeners("data")).toEqual(listeners);
			await withTimeout(closed.promise, 1000, "discard close");
			expect(events).toEqual(["E_SESSION_CLOSED", "close"]);
		});
	}
