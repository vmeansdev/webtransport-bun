/**
 * P3.3: Extended Chromium interop — reconnect storms, mixed concurrency, close/reset/stopSending.
 */

import { expect, test } from "@playwright/test";
import {
	BROWSER_READ_WITH_TIMEOUT_INIT_SCRIPT,
	createMonotonicDeadline,
	fetchWithTimeout,
	promiseWithTimeout,
	resolveInteropHealthUrl,
	resolveInteropOrigin,
} from "../browser-helpers.js";
import { getCertHashBase64 } from "../cert-hash.js";
import { isDatagramStats } from "../datagram-stats.js";
import {
	closeReconnect,
	cycleReclaimed,
	type Reclamation,
	reclaimed,
	reconnectCycles,
} from "../reconnect.js";

test.describe("P3.3 interop expansion", () => {
	test.beforeEach(async ({ page }) => {
		// Chromium reports why a WebTransport failed (the net error) only on
		// the console; keep it in the test log so a failure carries its cause.
		page.on("console", (message) => {
			if (message.type() === "error" || message.type() === "warning")
				console.log(`[chromium console.${message.type()}] ${message.text()}`);
		});
		await page.addInitScript({
			content: BROWSER_READ_WITH_TIMEOUT_INIT_SCRIPT,
		});
	});

	test("execution identity is the native addon", async () => {
		const deadline = createMonotonicDeadline(2_000);
		const response = await fetchWithTimeout(
			new URL("execution-identity", resolveInteropHealthUrl()),
			{
				cache: "no-store",
			},
			2_000,
			"interop execution identity fetch",
			deadline,
		);
		expect(response.ok).toBe(true);
		expect(
			await promiseWithTimeout(
				response.json(),
				2_000,
				"interop execution identity json",
				deadline,
			),
		).toEqual({
			executionIdentity: "native-addon",
		});
	});

	test("reconnect storm: rapid connect/close cycles complete without hang", async ({
		page,
	}) => {
		test.setTimeout(60_000);
		const reasons = Array.from({ length: 8 }, () => crypto.randomUUID());
		await page.addInitScript({
			content: `globalThis.__wtCloseReconnect = ${closeReconnect.toString()};`,
		});
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		const connectAndClose = (reason: string) =>
			page.evaluate(
				async ({ hash, url, reason }) => {
					const withTimeout = (
						globalThis as typeof globalThis & {
							__wtWithTimeout?: <T>(
								promise: PromiseLike<T>,
								timeoutMs: number,
								label: string,
							) => Promise<T>;
						}
					).__wtWithTimeout;
					if (!withTimeout)
						throw new Error("missing __wtWithTimeout init script");
					const opts = hash
						? {
								serverCertificateHashes: [
									{
										algorithm: "sha-256" as const,
										value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
									},
								],
							}
						: {};
					const wt = new WebTransport(url, opts);
					await withTimeout(wt.ready, 5_000, "reconnect ready");
					await globalThis.__wtCloseReconnect(wt, reason, 5_000, withTimeout);
				},
				{ hash: h, url: interopOrigin, reason },
			);
		// The close acknowledgement can precede server-side cleanup. On this
		// shared server, require both the matching event and drained gauges.
		async function waitForRelease(check: (snapshot: Reclamation) => boolean) {
			const deadline = createMonotonicDeadline(15_000);
			await expect
				.poll(
					async () => {
						const response = await fetchWithTimeout(
							resolveInteropHealthUrl("/close-events"),
							{ cache: "no-store" },
							2_000,
							"reconnect server events",
							deadline,
						);
						if (!response.ok) throw new Error("reconnect events unavailable");
						const snapshot = (await promiseWithTimeout(
							response.json(),
							2_000,
							"reconnect server evidence",
							deadline,
						)) as Reclamation;
						return check(snapshot);
					},
					{ timeout: 15_000 },
				)
				.toBe(true);
		}

		const result = await reconnectCycles(reasons, connectAndClose, (reason) =>
			waitForRelease((snapshot) => cycleReclaimed(snapshot, reason)),
		);
		expect(result).toBe(8);
		await waitForRelease((snapshot) => reclaimed(snapshot, reasons));
	});

	test("mixed stream/datagram concurrency: bidi + uni + datagrams in parallel", async ({
		page,
	}) => {
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		const result = await page.evaluate(
			async ({ hash, url }) => {
				const helpers = globalThis as typeof globalThis & {
					__wtReadWithTimeout?: <T>(
						reader: ReadableStreamDefaultReader<T>,
						timeoutMs: number,
						label: string,
					) => Promise<ReadableStreamReadResult<T>>;
					__wtWithTimeout?: <T>(
						promise: PromiseLike<T>,
						timeoutMs: number,
						label: string,
					) => Promise<T>;
				};
				const readWithTimeout = helpers.__wtReadWithTimeout;
				const withTimeout = helpers.__wtWithTimeout;
				if (!readWithTimeout || !withTimeout) {
					throw new Error("missing bounded browser init script");
				}
				const opts = hash
					? {
							serverCertificateHashes: [
								{
									algorithm: "sha-256" as const,
									value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
								},
							],
						}
					: {};
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "mixed interop ready");

				const [bidiRes, uniRes, dgramRes] = await Promise.all([
					(async () => {
						const s = await wt.createBidirectionalStream();
						const w = s.writable.getWriter();
						const r = s.readable.getReader();
						await w.write(new TextEncoder().encode("bidi"));
						await w.close();
						return globalThis.__wtReadEchoBytes(r, 4);
					})(),
					(async () => {
						const out = await wt.createUnidirectionalStream();
						const w = out.getWriter();
						await w.write(new TextEncoder().encode("uni"));
						await w.close();
						const reader = wt.incomingUnidirectionalStreams.getReader();
						const { value: stream } = await readWithTimeout(
							reader,
							5000,
							"interop expanded incoming uni handle read",
						);
						if (!stream) return null;
						return globalThis.__wtReadEchoBytes(stream.getReader(), 3);
					})(),
					(async () => {
						const w = wt.datagrams.writable.getWriter();
						await w.write(new TextEncoder().encode("dgram"));
						w.releaseLock();
						const r = wt.datagrams.readable.getReader();
						const { value } = await readWithTimeout(
							r,
							5000,
							"interop expanded datagram read",
						);
						return value ? Array.from(value) : null;
					})(),
				]);

				await wt.close();
				return { bidiRes, uniRes, dgramRes };
			},
			{
				hash: h,
				url: interopOrigin,
			},
		);

		expect(result.bidiRes).toEqual([...new TextEncoder().encode("bidi")]);
		expect(result.uniRes).toEqual([...new TextEncoder().encode("uni")]);
		expect(result.dgramRes).toEqual([...new TextEncoder().encode("dgram")]);
	});

	test("close with code and reason propagates to client", async ({ page }) => {
		// Ready wait (5s) + CI retry deadline (20s) must fit with margin.
		test.setTimeout(45_000);
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		const result = await page.evaluate(
			async ({ hash, url, closeDeadlineMs }) => {
				const withTimeout = (
					globalThis as typeof globalThis & {
						__wtWithTimeout?: <T>(
							promise: PromiseLike<T>,
							timeoutMs: number,
							label: string,
						) => Promise<T>;
					}
				).__wtWithTimeout;
				if (!withTimeout)
					throw new Error("missing __wtWithTimeout init script");
				const opts = hash
					? {
							serverCertificateHashes: [
								{
									algorithm: "sha-256" as const,
									value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
								},
							],
						}
					: {};
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "close propagation ready");
				// The close is triggered by a datagram, which is fire-and-forget:
				// on a loaded runner the single trigger can be dropped before the
				// server ever sees it. The server handler is idempotent (it closes
				// the session on first receipt), so re-send the trigger each second
				// until the close arrives or the overall deadline lapses.
				const trigger = new TextEncoder().encode("__WT_CLOSE_4001__");
				const sendTrigger = async () => {
					const w = wt.datagrams.writable.getWriter();
					try {
						await w.write(trigger);
					} catch {
						// Session already closing — the trigger got through.
					} finally {
						w.releaseLock();
					}
				};
				try {
					const deadlineAt = Date.now() + closeDeadlineMs;
					let info: unknown;
					for (;;) {
						await sendTrigger();
						try {
							info = await withTimeout(
								wt.closed,
								Math.min(1_000, Math.max(1, deadlineAt - Date.now())),
								"server close propagation",
							);
							break;
						} catch (e) {
							// Only the wait timing out means "trigger may have been
							// lost, try again". A genuine wt.closed rejection is the
							// signal this test exists for — and retrying it would
							// spin in microtasks (the rejected promise settles
							// instantly) while masking the real cause.
							const isTimeout =
								e instanceof Error && e.message.startsWith("timeout after");
							if (!isTimeout || Date.now() >= deadlineAt) throw e;
						}
					}
					return {
						code: (info as { closeCode?: number })?.closeCode ?? null,
						reason: (info as { reason?: string })?.reason ?? null,
					};
				} catch (e) {
					return { code: null, reason: (e as Error).message };
				}
			},
			{
				hash: h,
				url: interopOrigin,
				// CI runners under load have dropped the lone trigger datagram for
				// multiple seconds at a stretch; give the retry loop real headroom.
				closeDeadlineMs: process.env.CI ? 20_000 : 5_000,
			},
		);

		// Previously satisfied by the reason merely containing "Connection", which
		// a bare connection teardown also produces. The close capsule carries the
		// real code and reason, so assert them exactly.
		expect(result.code).toBe(4001);
		expect(result.reason).toBe("interop-close");
	});

	test("getStats returns connection stats when available", async ({ page }) => {
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		const result = await page.evaluate(
			async ({ hash, url }) => {
				const withTimeout = (
					globalThis as typeof globalThis & {
						__wtWithTimeout?: <T>(
							promise: PromiseLike<T>,
							timeoutMs: number,
							label: string,
						) => Promise<T>;
					}
				).__wtWithTimeout;
				if (!withTimeout)
					throw new Error("missing __wtWithTimeout init script");
				const opts = hash
					? {
							serverCertificateHashes: [
								{
									algorithm: "sha-256" as const,
									value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
								},
							],
						}
					: {};
				const wt = new WebTransport(url, opts);
				try {
					await withTimeout(wt.ready, 5_000, "stats interop ready");
					if (!("getStats" in wt) || typeof wt.getStats !== "function") {
						return { supported: false } as const;
					}
					const stats = await withTimeout<{ datagrams?: unknown }>(
						wt.getStats(),
						5_000,
						"stats interop getStats",
					);
					return { supported: true, datagrams: stats?.datagrams } as const;
				} finally {
					wt.close();
				}
			},
			{ hash: h, url: interopOrigin },
		);

		test.skip(
			!result.supported,
			"Browser does not implement WebTransport.getStats",
		);
		expect(isDatagramStats(result.datagrams)).toBe(true);
	});

	test("stream reset: writable.abort does not crash session", async ({
		page,
	}) => {
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		const result = await page.evaluate(
			async ({ hash, url }) => {
				const withTimeout = (
					globalThis as typeof globalThis & {
						__wtWithTimeout?: <T>(
							promise: PromiseLike<T>,
							timeoutMs: number,
							label: string,
						) => Promise<T>;
					}
				).__wtWithTimeout;
				if (!withTimeout)
					throw new Error("missing __wtWithTimeout init script");
				const opts = hash
					? {
							serverCertificateHashes: [
								{
									algorithm: "sha-256" as const,
									value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
								},
							],
						}
					: {};
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "reset interop ready");
				const s = await wt.createBidirectionalStream();
				const writer = s.writable.getWriter();
				await writer.write(new TextEncoder().encode("x"));
				await writer.abort("reset-test");
				try {
					const live = await withTimeout(
						wt.createBidirectionalStream(),
						5000,
						"new stream after abort",
					);
					const send = live.writable.getWriter();
					await withTimeout(
						send.write(new TextEncoder().encode("still open")),
						5000,
						"post-abort write",
					);
					await withTimeout(send.close(), 5000, "post-abort FIN");
					return await withTimeout(
						globalThis.__wtReadEchoBytes(live.readable.getReader(), 10),
						5000,
						"post-abort echo",
					);
				} finally {
					wt.close();
				}
			},
			{ hash: h, url: interopOrigin },
		);

		expect(result).toEqual([...new TextEncoder().encode("still open")]);
	});

	test("stream reset code round-trips through the WT_APPLICATION_ERROR remap", async ({
		page,
	}) => {
		await page.goto(resolveInteropHealthUrl());
		const h = getCertHashBase64();
		const interopOrigin = resolveInteropOrigin();

		// A WebTransport application error code does not travel as itself: draft
		// §4.4 maps it onto a reserved QUIC range on the way out and back on the
		// way in. Chromium does that mapping independently of us, so a code that
		// survives a server reset intact is proof both ends agree. 0x1e is the
		// mapping's period, so a code just past a multiple of it lands right after
		// one of the skipped reserved values — the arithmetic most likely to be
		// wrong. 0x1e * 7 + 1 = 211.
		const RESET_CODE = 211;

		const result = await page.evaluate(
			async ({ hash, url, code }) => {
				const helpers = globalThis as typeof globalThis & {
					__wtReadWithTimeout?: <T>(
						reader: ReadableStreamDefaultReader<T>,
						timeoutMs: number,
						label: string,
					) => Promise<ReadableStreamReadResult<T>>;
					__wtWithTimeout?: <T>(
						promise: PromiseLike<T>,
						timeoutMs: number,
						label: string,
					) => Promise<T>;
				};
				const readWithTimeout = helpers.__wtReadWithTimeout;
				const withTimeout = helpers.__wtWithTimeout;
				if (!readWithTimeout || !withTimeout)
					throw new Error("missing bounded browser init script");
				const opts = hash
					? {
							serverCertificateHashes: [
								{
									algorithm: "sha-256" as const,
									value: Uint8Array.from(atob(hash), (c) => c.charCodeAt(0)),
								},
							],
						}
					: {};
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "reset code ready");

				const incoming = wt.incomingUnidirectionalStreams.getReader();
				const w = wt.datagrams.writable.getWriter();
				await w.write(new TextEncoder().encode(`__WT_RESET_${code}__`));

				const { value: stream } = await readWithTimeout(
					incoming,
					5_000,
					"reset code incoming uni",
				);
				if (!stream) return { errorName: null, streamErrorCode: null };
				// Chromium only delivers a reset for a stream it has already handed to
				// script, so ask the server to fire it now (see the harness).
				await w.write(new TextEncoder().encode("__WT_RESET_FIRE__"));
				w.releaseLock();

				const reader = (stream as ReadableStream<Uint8Array>).getReader();
				try {
					// Drain until the reset surfaces as a read rejection.
					for (;;) {
						const { done } = await readWithTimeout(
							reader,
							5_000,
							"reset code read",
						);
						if (done) return { errorName: "closed", streamErrorCode: null };
					}
				} catch (e) {
					const err = e as { name?: string; streamErrorCode?: number };
					return {
						errorName: err?.name ?? null,
						streamErrorCode: err?.streamErrorCode ?? null,
					};
				}
			},
			{ hash: h, url: interopOrigin, code: RESET_CODE },
		);

		expect(result?.errorName).toBe("WebTransportError");
		expect(result?.streamErrorCode).toBe(RESET_CODE);
	});
});
