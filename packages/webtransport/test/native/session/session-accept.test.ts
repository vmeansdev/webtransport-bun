/**
 * P0-A: session accept callback is invoked and session.closed settles
 */

import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_LIMIT_EXCEEDED,
	WebTransport,
	WebTransportError,
} from "../../../src/index.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";

async function connectWithRetry(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 6000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		try {
			return await connect(url, opts);
		} catch (err) {
			if (!(err instanceof WebTransportError) || err.code !== E_LIMIT_EXCEEDED)
				throw err;
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}

async function waitUntil(
	condition: () => boolean,
	timeoutMs: number,
	intervalMs = 50,
): Promise<boolean> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (condition()) return true;
		await Bun.sleep(intervalMs);
	}
	return condition();
}

async function openWTWithRetry(
	url: string,
	opts: ConstructorParameters<typeof WebTransport>[1],
	timeoutMs = 10000,
): Promise<WebTransport> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		const wt = new WebTransport(url, opts);
		try {
			await wt.ready;
			return wt;
		} catch (err) {
			wt.close();
			if (!(err instanceof WebTransportError) || err.code !== E_LIMIT_EXCEEDED)
				throw err;
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("openWTWithRetry: timed out");
}

describe("session accept (P0-A)", () => {
	it("onSession called when client connects", async () => {
		const sessions: any[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			const seen = await waitUntil(() => sessions.length >= 1, 8000);
			expect(seen).toBe(true);
			expect(sessions).toHaveLength(1);
			expect(sessions[0]).toBeDefined();
			expect(sessions[0].id).toBeDefined();
			expect(typeof sessions[0].id).toBe("string");
		} finally {
			client?.close();
			await server.close();
		}
	}, 30000);

	it("closed promise settles when session ends", async () => {
		const sessions: any[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			const accepted = await waitUntil(() => sessions.length >= 1, 8000);
			expect(accepted).toBe(true);
			expect(sessions).toHaveLength(1);

			const closedPromise = sessions[0].closed;
			expect(
				await Promise.race([
					closedPromise.then(() => "early"),
					Bun.sleep(0).then(() => "pending"),
				]),
			).toBe("pending");
			client.close();
			const info = await withTimeout(closedPromise, 5000, "default peer close");
			expect(info, "omitted close info uses the default pair").toMatchObject({
				code: 0,
				reason: "",
			});
		} finally {
			client?.close();
			await server.close();
		}
	}, 20000);

	it("client-initiated close propagates code and reason to server session.closed", async () => {
		const sessions: any[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			const accepted = await waitUntil(() => sessions.length >= 1, 8000);
			expect(accepted).toBe(true);
			expect(sessions).toHaveLength(1);
			const closedInfoPromise = sessions[0].closed;
			client.close({ code: 4999, reason: "Done streaming." });
			const closeInfo = await Promise.race([
				closedInfoPromise,
				Bun.sleep(5000).then(() => ({ code: -1, reason: "timeout" })),
			]);
			expect((closeInfo as any).code).toBe(4999);
			expect((closeInfo as any).reason).toBe("Done streaming.");
		} finally {
			client?.close();
			await server.close();
		}
	}, 20000);

	it("client-initiated close code/reason propagate reliably across repeated sessions", async () => {
		const sessions: any[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		const runs = 20;
		try {
			for (let i = 0; i < runs; i++) {
				const client = await connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { insecureSkipVerify: true },
					},
				);
				const accepted = await waitUntil(() => sessions.length > i, 8000);
				expect(accepted).toBe(true);
				expect(sessions).toHaveLength(i + 1);
				const session = sessions[i];
				const closedInfoPromise = session.closed;
				const code = 4999 + i;
				const reason = `Done streaming session ${i}.`;
				client.close({ code, reason });
				const closeInfo = await Promise.race([
					closedInfoPromise,
					Bun.sleep(5000).then(() => ({ code: -1, reason: "timeout" })),
				]);
				expect((closeInfo as any).code).toBe(code);
				expect((closeInfo as any).reason).toBe(reason);
				expect(sessions).toHaveLength(i + 1);
			}
		} finally {
			await server.close();
		}
	}, 120000);

	it("writer.close before read still preserves session close code/reason", async () => {
		const sessions: import("../../../src/index.js").ServerSession[] = [];
		let echo: Promise<void> | undefined;
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
				echo = (async () => {
					const incoming = s.incomingBidirectionalStreams.getReader();
					const first = await readWithTimeout(
						incoming,
						5000,
						"session accept incoming bidi",
					);
					incoming.releaseLock();
					if (first.done) throw new Error("session ended without echo stream");
					const reader = first.value.readable.getReader();
					const chunks: number[] = [];
					try {
						while (true) {
							const { done, value } = await readWithTimeout(
								reader,
								4000,
								"session accept server bidi read",
							);
							if (done) break;
							if (!value.byteLength || chunks.length + value.byteLength > 4)
								throw new Error("unexpected echo request length");
							chunks.push(...value);
						}
					} finally {
						reader.releaseLock();
					}
					const writer = first.value.writable.getWriter();
					try {
						await withTimeout(
							writer.write(new Uint8Array(chunks)),
							5000,
							"server echo send",
						);
						await withTimeout(writer.close(), 5000, "server echo FIN");
					} finally {
						writer.releaseLock();
					}
				})();
				return echo;
			},
		});

		let wt: WebTransport | undefined;
		try {
			wt = await openWTWithRetry(`https://127.0.0.1:${server.address.port}`, {
				tls: { insecureSkipVerify: true },
			});
			const accepted = await waitUntil(() => sessions.length >= 1, 8000);
			expect(accepted).toBe(true);
			expect(sessions).toHaveLength(1);
			const session = sessions[0];
			if (!session || !echo) throw new Error("missing echo handler");
			const serverClosedPromise = session.closed;

			const { readable, writable } = await wt.createBidirectionalStream();
			const writer = writable.getWriter();
			await withTimeout(
				writer.write(new Uint8Array([1, 2, 3, 4])),
				5000,
				"send echo request",
			);
			await withTimeout(writer.ready, 5000, "echo request ready");
			await withTimeout(writer.close(), 5000, "echo request FIN");

			const reader = readable.getReader();
			const echoed: number[] = [];
			try {
				while (true) {
					const result = await readWithTimeout(
						reader,
						5000,
						"session accept client bidi echo read",
					);
					if (result.done) break;
					expect(result.value.byteLength).toBeGreaterThan(0);
					expect(
						echoed.length + result.value.byteLength,
						"echo must not contain trailing bytes",
					).toBeLessThanOrEqual(4);
					echoed.push(...result.value);
				}
				expect(echoed).toEqual([1, 2, 3, 4]);
			} finally {
				reader.releaseLock();
			}

			await echo;
			wt.close({ closeCode: 4999, reason: "Done streaming." });
			const clientCloseInfo = await Promise.race([
				wt.closed,
				Bun.sleep(5000).then(() => ({ closeCode: -1, reason: "timeout" })),
			]);
			expect((clientCloseInfo as any).closeCode).toBe(4999);
			expect((clientCloseInfo as any).reason).toBe("Done streaming.");

			const serverCloseInfo = await Promise.race([
				serverClosedPromise,
				Bun.sleep(5000).then(() => ({ code: -1, reason: "timeout" })),
			]);
			expect((serverCloseInfo as any).code).toBe(4999);
			expect((serverCloseInfo as any).reason).toBe("Done streaming.");
		} finally {
			wt?.close();
			await server.close();
		}
	}, 30000);
});
