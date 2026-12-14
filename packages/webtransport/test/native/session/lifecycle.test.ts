/**
 * Lifecycle smoke tests:
 * - session closed promises settle on server close
 * - server close does not hang
 * - metrics snapshot shape remains stable
 */

import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";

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

describe("lifecycle", () => {
	it("onSession sync throw is handled and surfaced via log callback", async () => {
		const logs: string[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {
				throw new Error("sync boom");
			},
			log: (e) => {
				logs.push(`${e.level}:${e.msg}`);
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const saw = await waitUntil(
				() =>
					logs.some(
						(line) =>
							line.includes("E_INTERNAL: onSession callback threw") &&
							line.includes("sync boom"),
					),
				5000,
			);
			expect(saw).toBe(true);
			const closedResult = await Promise.race([
				client.closed.then((info) => ({ ok: true, info })),
				Bun.sleep(5000).then(() => ({ ok: false })),
			]);
			expect(closedResult).toMatchObject({
				ok: true,
				info: { code: 0, reason: "E_INTERNAL" },
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("onSession async rejection is handled and surfaced via log callback", async () => {
		const logs: string[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: async () => {
				throw new Error("async boom");
			},
			log: (e) => {
				logs.push(`${e.level}:${e.msg}`);
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const saw = await waitUntil(
				() =>
					logs.some(
						(line) =>
							line.includes("E_INTERNAL: onSession callback rejected") &&
							line.includes("async boom"),
					),
				5000,
			);
			expect(saw).toBe(true);
			const closedResult = await Promise.race([
				client.closed.then((info) => ({ ok: true, info })),
				Bun.sleep(5000).then(() => ({ ok: false })),
			]);
			expect(closedResult).toMatchObject({
				ok: true,
				info: { code: 0, reason: "E_INTERNAL" },
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("log callback throw does not break event handling", async () => {
		let sessions = 0;
		let logged = false;
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {
				sessions++;
				if (sessions === 1) throw new Error("invoke logger");
			},
			log: (event) => {
				if (event.msg.includes("invoke logger")) logged = true;
				throw new Error("logger failed");
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			expect(await waitUntil(() => logged, 5000)).toBe(true);
			const second = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true },
				},
			);
			try {
				expect(await waitUntil(() => sessions === 2, 5000)).toBe(true);
			} finally {
				second.close();
			}
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server close => session closed promises settle", async () => {
		const sessions: any[] = [];
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
		try {
			const accepted = await waitUntil(() => sessions.length >= 1, 8000);
			expect(accepted).toBe(true);

			const closedPromises = sessions.map((s) => s.closed);
			await server.close();

			const results = await Promise.race([
				Promise.all(
					closedPromises.map((p: Promise<any>) =>
						p.then((v: any) => ({ ok: true, v })),
					),
				),
				Bun.sleep(5000).then(() => null),
			]);
			expect(results).not.toBeNull();
			expect(results).toEqual([
				{ ok: true, v: { code: 3993, reason: "E_SERVER_CLOSING" } },
			]);
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("server close resolves without hanging", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		const closePromise = server.close();
		await expect(closePromise).resolves.toBeUndefined();
	});

	it("metricsSnapshot after close reports released resources", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{ tls: { insecureSkipVerify: true } },
			);
			try {
				expect(
					await waitUntil(
						() => server.metricsSnapshot().sessionsActive === 1,
						5000,
					),
				).toBe(true);
				await server.close();
				const m = server.metricsSnapshot();
				expect(m.sessionsActive).toBe(0);
				expect(m.streamsActive).toBe(0);
				expect(m.queuedBytesGlobal).toBe(0);
				expect(m.limitExceededCount).toBe(0);
			} finally {
				client.close();
			}
		} finally {
			await server.close();
		}
	}, 15000);
});
