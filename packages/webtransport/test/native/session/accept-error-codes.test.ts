/**
 * N6a: stream accept/open errors are mapped to one stable code, once.
 * A session ending (local close, peer close, idle timeout) ends the Node-style
 * incoming stream iterators cleanly and the cause is read from `closed`. The
 * W3C `WebTransport` facade readables do the same except on an idle timeout,
 * where they error with E_SESSION_IDLE_TIMEOUT (W3C cleanup algorithm). Opening a
 * stream on an ended session rejects with a single clean stable code.
 */

import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	WebTransport,
	WebTransportError,
} from "../../../src/index.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withHarness,
	withTimeout,
} from "../../helpers/harness.js";
import { nextPort } from "../../helpers/network.js";

const BASE_PORT = 22600;
const IDLE_LIMITS = { idleTimeoutMs: 1000, keepAliveIntervalMs: 0 };
const WAIT_MS = 6000;

type Harness = Parameters<Parameters<typeof withHarness>[0]>[0];

async function startServer(h: Harness, limits?: Record<string, number>) {
	const port = nextPort(BASE_PORT, 300);
	const sessions: any[] = [];
	h.track(
		createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			...(limits ? { limits } : {}),
			onSession: (s) => {
				sessions.push(s);
			},
		}),
	);
	await Bun.sleep(1500);
	return { url: `https://127.0.0.1:${port}`, sessions };
}

async function expectCleanCode(promise: Promise<unknown>, code: string) {
	let thrown: unknown;
	try {
		await withTimeout(promise, WAIT_MS, `expect reject ${code}`);
	} catch (err) {
		thrown = err;
	}
	expect(thrown).toBeInstanceOf(WebTransportError);
	const err = thrown as WebTransportError;
	expect(err.code).toBe(code as never);
	expect(err.message).not.toContain("codeless");
	expect(err.message).not.toContain("GenericFailure");
}

describe("N6a accept/open error mapping", () => {
	it("idle timeout ends client incoming bidi and uni iteration cleanly, closed carries the cause", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const client = h.track(
				await connect(url, {
					tls: { insecureSkipVerify: true },
					limits: IDLE_LIMITS,
				}),
			);
			const bidi = client
				.incomingBidirectionalStreams()
				[Symbol.asyncIterator]();
			const uni = client
				.incomingUnidirectionalStreams()
				[Symbol.asyncIterator]();
			const [b, u] = await Promise.all([
				nextWithTimeout(bidi, WAIT_MS, "client bidi accept ends"),
				nextWithTimeout(uni, WAIT_MS, "client uni accept ends"),
			]);
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
			const info = await withTimeout(client.closed, WAIT_MS, "client closed");
			expect(info.code).toBe(3990);
			expect(String(info.reason)).toContain(E_SESSION_IDLE_TIMEOUT);
		});
	});

	it("idle timeout errors the W3C facade incoming stream readers with E_SESSION_IDLE_TIMEOUT", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const wt = new WebTransport(url, {
				tls: { insecureSkipVerify: true },
				limits: IDLE_LIMITS,
			});
			h.track({ close: () => wt.close() });
			await withTimeout(wt.ready, WAIT_MS, "wt ready");
			const bidi = wt.incomingBidirectionalStreams.getReader();
			const uni = wt.incomingUnidirectionalStreams.getReader();
			const bidiRead = readWithTimeout(bidi, WAIT_MS, "facade bidi read");
			const uniRead = readWithTimeout(uni, WAIT_MS, "facade uni read");
			const settled = await Promise.allSettled([bidiRead, uniRead]);
			for (const outcome of settled) {
				expect(outcome.status).toBe("rejected");
				const reason = (outcome as PromiseRejectedResult).reason;
				expect(reason).toBeInstanceOf(WebTransportError);
				expect((reason as WebTransportError).code).toBe(E_SESSION_IDLE_TIMEOUT);
			}
			// A read after the error rejects with the same error.
			await expectCleanCode(
				readWithTimeout(bidi, WAIT_MS, "facade bidi read after idle"),
				E_SESSION_IDLE_TIMEOUT,
			);
			const info = await withTimeout(wt.closed, WAIT_MS, "wt closed");
			expect(info.closeCode).toBe(3990);
			expect(String(info.reason)).toContain(E_SESSION_IDLE_TIMEOUT);
		});
	});

	it("strictW3CErrors maps the facade idle error through the existing mapping", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const wt = new WebTransport(url, {
				tls: { insecureSkipVerify: true },
				limits: IDLE_LIMITS,
				strictW3CErrors: true,
			});
			h.track({ close: () => wt.close() });
			await withTimeout(wt.ready, WAIT_MS, "wt ready");
			const reader = wt.incomingUnidirectionalStreams.getReader();
			let thrown: unknown;
			try {
				await readWithTimeout(reader, WAIT_MS, "strict facade uni read");
			} catch (err) {
				thrown = err;
			}
			expect(thrown).toBeInstanceOf(WebTransportError);
			expect((thrown as WebTransportError).code).toBe(E_SESSION_IDLE_TIMEOUT);
			expect((thrown as WebTransportError).name).toBe("InvalidStateError");
		});
	});

	it("local close ends the W3C facade incoming stream readers cleanly", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const wt = new WebTransport(url, { tls: { insecureSkipVerify: true } });
			h.track({ close: () => wt.close() });
			await withTimeout(wt.ready, WAIT_MS, "wt ready");
			const bidi = wt.incomingBidirectionalStreams.getReader();
			const uni = wt.incomingUnidirectionalStreams.getReader();
			const pending = Promise.all([
				readWithTimeout(bidi, WAIT_MS, "facade bidi read ends on local close"),
				readWithTimeout(uni, WAIT_MS, "facade uni read ends on local close"),
			]);
			await Bun.sleep(100);
			wt.close();
			const [b, u] = await pending;
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
		});
	});

	it("peer application close ends the W3C facade incoming stream readers cleanly", async () => {
		await withHarness(async (h) => {
			const { url, sessions } = await startServer(h);
			const wt = new WebTransport(url, { tls: { insecureSkipVerify: true } });
			h.track({ close: () => wt.close() });
			await withTimeout(wt.ready, WAIT_MS, "wt ready");
			await waitFor(() => sessions[0], Boolean, WAIT_MS, 25, "server session");
			const bidi = wt.incomingBidirectionalStreams.getReader();
			const uni = wt.incomingUnidirectionalStreams.getReader();
			const pending = Promise.all([
				readWithTimeout(bidi, WAIT_MS, "facade bidi read ends on peer close"),
				readWithTimeout(uni, WAIT_MS, "facade uni read ends on peer close"),
			]);
			await Bun.sleep(100);
			sessions[0].close({ code: 7, reason: "bye" });
			const [b, u] = await pending;
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
		});
	});

	it("peer application close ends the client iteration cleanly", async () => {
		await withHarness(async (h) => {
			const { url, sessions } = await startServer(h);
			const client = h.track(
				await connect(url, { tls: { insecureSkipVerify: true } }),
			);
			await waitFor(() => sessions[0], Boolean, WAIT_MS, 25, "server session");
			const bidi = client
				.incomingBidirectionalStreams()
				[Symbol.asyncIterator]();
			const uni = client
				.incomingUnidirectionalStreams()
				[Symbol.asyncIterator]();
			const pending = Promise.all([
				nextWithTimeout(bidi, WAIT_MS, "bidi accept ends on peer close"),
				nextWithTimeout(uni, WAIT_MS, "uni accept ends on peer close"),
			]);
			await Bun.sleep(100);
			sessions[0].close({ code: 7, reason: "bye" });
			const [b, u] = await pending;
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
			await expectCleanCode(
				client.createBidirectionalStream(),
				E_SESSION_CLOSED,
			);
			await expectCleanCode(
				client.createUnidirectionalStream(),
				E_SESSION_CLOSED,
			);
		});
	});

	it("local close ends the client iteration cleanly", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const client = h.track(
				await connect(url, { tls: { insecureSkipVerify: true } }),
			);
			const bidi = client
				.incomingBidirectionalStreams()
				[Symbol.asyncIterator]();
			const uni = client
				.incomingUnidirectionalStreams()
				[Symbol.asyncIterator]();
			const pending = Promise.all([
				nextWithTimeout(bidi, WAIT_MS, "bidi accept ends on local close"),
				nextWithTimeout(uni, WAIT_MS, "uni accept ends on local close"),
			]);
			await Bun.sleep(100);
			client.close();
			const [b, u] = await pending;
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
		});
	});

	it("opening streams after an idle timeout rejects with one clean stable code", async () => {
		await withHarness(async (h) => {
			const { url } = await startServer(h);
			const client = h.track(
				await connect(url, {
					tls: { insecureSkipVerify: true },
					limits: IDLE_LIMITS,
				}),
			);
			const info = await withTimeout(client.closed, WAIT_MS, "client closed");
			expect(String(info.reason)).toContain(E_SESSION_IDLE_TIMEOUT);
			// Once `closed` has settled the JS session short-circuits to
			// E_SESSION_CLOSED; the cause stays readable on `closed`.
			await expectCleanCode(
				client.createBidirectionalStream(),
				E_SESSION_CLOSED,
			);
			await expectCleanCode(
				client.createUnidirectionalStream(),
				E_SESSION_CLOSED,
			);
		});
	});

	it("server incoming streams end cleanly when the client idled out", async () => {
		await withHarness(async (h) => {
			const { url, sessions } = await startServer(h, IDLE_LIMITS);
			const client = h.track(
				await connect(url, { tls: { insecureSkipVerify: true } }),
			);
			await waitFor(() => sessions[0], Boolean, WAIT_MS, 25, "server session");
			const bidi: ReadableStreamDefaultReader<unknown> =
				sessions[0].incomingBidirectionalStreams.getReader();
			const uni: ReadableStreamDefaultReader<unknown> =
				sessions[0].incomingUnidirectionalStreams.getReader();
			const [b, u] = await Promise.all([
				readWithTimeout(bidi, WAIT_MS, "server bidi read ends"),
				readWithTimeout(uni, WAIT_MS, "server uni read ends"),
			]);
			expect(b.done).toBe(true);
			expect(u.done).toBe(true);
			const info: { reason?: string } = await withTimeout(
				sessions[0].closed,
				WAIT_MS,
				"server closed",
			);
			expect(String(info.reason)).toContain(E_SESSION_IDLE_TIMEOUT);
			client.close();
		});
	});
});
