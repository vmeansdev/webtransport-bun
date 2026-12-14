/**
 * W3C facade conformance: sendOrder direction, constructor URL validation,
 * close() while connecting, and the documented absence of datagram attributes.
 * Waits are bounded; native cases use a real local server.
 */

import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import {
	createServer,
	E_SESSION_CLOSED,
	type ServerSession,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
} from "../../src/shared/errors.js";
import { removeGroupFromRotation } from "../../src/shared/send-rotation.js";
import {
	type SendPolicy,
	SendScheduler,
} from "../../src/shared/send-scheduler.js";
import type { WasmSession } from "../../src/wasm/api.js";
import { WasmWebTransport } from "../../src/wasm/facade/wasm-webtransport.js";
import { withTimeout } from "../helpers/harness.js";
import { openWTWithRetry } from "../helpers/network.js";

const WAIT_MS = 8000;
const INSECURE = { tls: { insecureSkipVerify: true } } as const;
const EMPTY_TLS = { certPem: "", keyPem: "" };

const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown) => {
	unhandled.push(reason);
};

beforeAll(() => {
	process.on("unhandledRejection", onUnhandled);
});
afterAll(() => {
	process.off("unhandledRejection", onUnhandled);
});

function enqueueAll(
	scheduler: SendScheduler,
	policies: SendPolicy[],
): { order: string[]; done: Promise<void[]> } {
	const order: string[] = [];
	const done = Promise.all(
		policies.map((p, i) =>
			scheduler.enqueue(p, async () => {
				order.push(`${p.groupId}:${p.sendOrder}:${i}`);
			}),
		),
	);
	return { order, done };
}

describe("SendScheduler order (shared by native and wasm facades)", () => {
	it("retires the drained group without skipping its successor", () => {
		const order = [5, 7, 9];
		const next = removeGroupFromRotation(order, 7, 2);
		expect(order, "drained group must leave the rotation").toEqual([5, 9]);
		expect(order[next]).toBe(9);
		expect(removeGroupFromRotation(order, 7, next)).toBe(next);
		expect(order).toEqual([5, 9]);
		const first = removeGroupFromRotation(order, 9, 0);
		expect(order[first]).toBe(5);
		removeGroupFromRotation(order, 5, first);
		expect(order).toEqual([]);
	});

	it("dispatches higher sendOrder first within one tick", async () => {
		const s = new SendScheduler();
		const { order, done } = enqueueAll(
			s,
			[1, 5, 3].map((sendOrder) => ({ groupId: 0, sendOrder })),
		);
		await withTimeout(done, WAIT_MS, "scheduler drain");
		expect(order.map((o) => Number(o.split(":")[1]))).toEqual([5, 3, 1]);
	});

	it("keeps enqueue order for equal sendOrder", async () => {
		const s = new SendScheduler();
		const { order, done } = enqueueAll(
			s,
			[2, 2, 2].map((sendOrder) => ({ groupId: 0, sendOrder })),
		);
		await withTimeout(done, WAIT_MS, "scheduler drain");
		expect(order.map((o) => o.split(":")[2])).toEqual(["0", "1", "2"]);
	});

	it("orders each group independently and round-robins between groups", async () => {
		const s = new SendScheduler();
		const { order, done } = enqueueAll(s, [
			{ groupId: 1, sendOrder: 1 },
			{ groupId: 1, sendOrder: 9 },
			{ groupId: 2, sendOrder: 4 },
			{ groupId: 2, sendOrder: 7 },
		]);
		await withTimeout(done, WAIT_MS, "scheduler drain");
		const byGroup = (g: number) =>
			order
				.filter((o) => o.startsWith(`${g}:`))
				.map((o) => Number(o.split(":")[1]));
		expect(byGroup(1)).toEqual([9, 1]);
		expect(byGroup(2)).toEqual([7, 4]);
		expect(order.map((o) => o.split(":")[0])).toEqual(["1", "2", "1", "2"]);
	});
});

describe("native facade constructor URL validation", () => {
	function thrown(fn: () => unknown): WebTransportError {
		try {
			fn();
		} catch (err) {
			expect(err).toBeInstanceOf(WebTransportError);
			return err as WebTransportError;
		}
		throw new Error("constructor did not throw synchronously");
	}

	it("throws synchronously for a fragment URL, with code and strict name", () => {
		const e = thrown(() => new WebTransport("https://127.0.0.1:1/#frag"));
		expect(e.code).toBe(E_INVALID_ARGUMENT);
		const strict = thrown(
			() =>
				new WebTransport("https://127.0.0.1:1/#frag", {
					strictW3CErrors: true,
				}),
		);
		expect(strict.code).toBe(E_INVALID_ARGUMENT);
		expect(strict.name).toBe("SyntaxError");
	});

	it("throws synchronously for a non-https scheme", () => {
		const e = thrown(() => new WebTransport("http://127.0.0.1:1/"));
		expect(e.code).toBe(E_UNSUPPORTED_ARGUMENT);
		const strict = thrown(
			() => new WebTransport("http://127.0.0.1:1/", { strictW3CErrors: true }),
		);
		expect(strict.code).toBe(E_UNSUPPORTED_ARGUMENT);
		expect(strict.name).toBe("SyntaxError");
	});

	it("throws synchronously for an unparsable URL", () => {
		const e = thrown(() => new WebTransport("not a url"));
		expect(e.code).toBe(E_INVALID_ARGUMENT);
		const strict = thrown(
			() => new WebTransport("not a url", { strictW3CErrors: true }),
		);
		expect(strict.code).toBe(E_INVALID_ARGUMENT);
		expect(strict.name).toBe("SyntaxError");
	});
});

describe("native facade lifecycle against a real server", () => {
	let server: ReturnType<typeof createServer>;
	let port: number;
	const sessions: ServerSession[] = [];

	beforeAll(() => {
		server = createServer({
			port: 0,
			tls: EMPTY_TLS,
			onSession: (s) => {
				sessions.push(s);
			},
		});
		port = server.address.port;
	});
	afterAll(async () => {
		await server.close();
	});

	it("a normal connect still resolves ready", async () => {
		const wt = await openWTWithRetry(`https://127.0.0.1:${port}/`, INSECURE);
		try {
			await withTimeout(wt.ready, WAIT_MS, "ready");
		} finally {
			wt.close();
			expect(wt._getState()).toBe("draining");
			await withTimeout(wt.closed, WAIT_MS, "closed");
			expect(wt._getState()).toBe("closed");
		}
	});

	it("a late successful native connection receives the early close pair", async () => {
		const accepted = Promise.withResolvers<ServerSession>();
		const peer = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: EMPTY_TLS,
			onSession: (session) => accepted.resolve(session),
		});
		try {
			const wt = new WebTransport(
				`https://127.0.0.1:${peer.address.port}/`,
				INSECURE,
			);
			const outcomes = Promise.allSettled([wt.ready, wt.closed]);
			wt.close({ closeCode: 7, reason: "early" });
			await withTimeout(outcomes, WAIT_MS, "local close");
			const session = await withTimeout(
				accepted.promise,
				WAIT_MS,
				"late native accept",
			);
			expect(
				await withTimeout(session.closed, WAIT_MS, "late connection close"),
			).toMatchObject({ code: 7, reason: "early" });
		} finally {
			await peer.close();
		}
	});
	it("close() while connecting rejects ready and closed without unhandled rejections", async () => {
		unhandled.length = 0;
		const wt = new WebTransport(`https://127.0.0.1:${port}/`, INSECURE);
		const readyOutcome = wt.ready.then(
			() => "resolved" as const,
			(e: unknown) => e,
		);
		const closedOutcome = wt.closed.then(
			() => "resolved" as const,
			(e: unknown) => e,
		);
		wt.close({ closeCode: 7, reason: "early" });
		const r = await withTimeout(readyOutcome, WAIT_MS, "ready outcome");
		const c = await withTimeout(closedOutcome, WAIT_MS, "closed outcome");
		expect(r).toBeInstanceOf(WebTransportError);
		expect(c).toBeInstanceOf(WebTransportError);
		expect((r as WebTransportError).code).toBe(E_SESSION_CLOSED);
		expect((r as WebTransportError).source).toBe("session");
		expect(c).toBe(r);
		// Let any late connect success / failure settle, then check nothing leaked.
		await Bun.sleep(300);
		expect(unhandled).toEqual([]);
	});

	it("datagram attributes from the W3C draft are absent on the native facade", async () => {
		const wt = await openWTWithRetry(`https://127.0.0.1:${port}/`, INSECURE);
		try {
			await withTimeout(wt.ready, WAIT_MS, "ready");
			const d = wt.datagrams as unknown as Record<string, unknown>;
			for (const k of [
				"incomingMaxAge",
				"outgoingMaxAge",
				"incomingHighWaterMark",
				"outgoingHighWaterMark",
			]) {
				expect(k in d).toBe(false);
			}
		} finally {
			wt.close();
			await withTimeout(wt.closed, WAIT_MS, "closed");
		}
	});

	it("streams with different sendOrder written in one tick dispatch higher first", async () => {
		const wt = await openWTWithRetry(`https://127.0.0.1:${port}/`, INSECURE);
		const original = SendScheduler.prototype.enqueue;
		const dispatched: number[] = [];
		SendScheduler.prototype.enqueue = function (
			this: SendScheduler,
			policy: SendPolicy,
			run: () => Promise<void>,
		) {
			return original.call(this, policy, async () => {
				dispatched.push(policy.sendOrder);
				return run();
			});
		};
		try {
			await withTimeout(wt.ready, WAIT_MS, "ready");
			const orders = [1, 9, 4];
			const writers: WritableStreamDefaultWriter<Uint8Array>[] = [];
			for (const sendOrder of orders) {
				const w = await withTimeout(
					wt.createUnidirectionalStream({ sendOrder }),
					WAIT_MS,
					"open uni",
				);
				writers.push(w.getWriter());
			}
			dispatched.length = 0;
			await withTimeout(
				Promise.all(writers.map((w) => w.write(new Uint8Array([1])))),
				WAIT_MS,
				"writes",
			);
			expect(dispatched).toEqual([9, 4, 1]);
		} finally {
			SendScheduler.prototype.enqueue = original;
			wt.close();
			await withTimeout(wt.closed, WAIT_MS, "closed");
		}
	});
});

describe("wasm facade datagram attributes", () => {
	it("incoming/outgoing max age and high water marks are absent", () => {
		const session = {
			ready: Promise.resolve(),
			closed: new Promise(() => {}),
			draining: new Promise<void>(() => {}),
			maxDatagramSize: 1200,
			backpressureTimeoutMs: 5000,
			isClosingOrClosed: false,
			onDatagram() {},
			onIncomingStream() {},
			close() {},
		} as unknown as WasmSession;
		const facade = new WasmWebTransport(session);
		const d = facade.datagrams as unknown as Record<string, unknown>;
		for (const k of [
			"incomingMaxAge",
			"outgoingMaxAge",
			"incomingHighWaterMark",
			"outgoingHighWaterMark",
		]) {
			expect(k in d).toBe(false);
		}
	});
});
