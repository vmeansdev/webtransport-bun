import { expect, test } from "@playwright/test";
import {
	BROWSER_READ_WITH_TIMEOUT_INIT_SCRIPT,
	createMonotonicDeadline,
	fetchWithTimeout,
	promiseWithTimeout,
} from "../browser-helpers.js";

// WebKit implements only `datagrams.createWritable()`; Chromium and Firefox
// still offer the older `datagrams.writable`. The specs take whichever exists.
type DatagramsWithCreateWritable = {
	createWritable(): WritableStream<Uint8Array>;
};

const HEALTH_URL = "http://127.0.0.1:4436";
const QUIC_URL = "https://127.0.0.1:4435";

test.beforeEach(async ({ page }) => {
	await page.addInitScript({ content: BROWSER_READ_WITH_TIMEOUT_INIT_SCRIPT });
});

async function fetchCertHash(): Promise<string> {
	const deadline = createMonotonicDeadline(2_000);
	const res = await fetchWithTimeout(
		`${HEALTH_URL}/cert-hash`,
		undefined,
		2_000,
		"wasm cert-hash fetch",
		deadline,
	);
	if (!res.ok) throw new Error("failed cert-hash response");
	const json = (await promiseWithTimeout(
		res.json(),
		2_000,
		"wasm cert-hash json",
		deadline,
	)) as {
		hashBase64?: string;
		executionIdentity?: string;
	};
	if (json.executionIdentity !== "wasm-under-bun") {
		throw new Error(`wrong execution identity: ${json.executionIdentity}`);
	}
	if (!json.hashBase64) throw new Error("no cert hash from health server");
	return json.hashBase64;
}

test("execution identity is WASM under Bun", async () => {
	const deadline = createMonotonicDeadline(2_000);
	const response = await fetchWithTimeout(
		`${HEALTH_URL}/execution-identity`,
		{
			cache: "no-store",
		},
		2_000,
		"wasm execution identity fetch",
		deadline,
	);
	expect(response.ok).toBe(true);
	expect(
		await promiseWithTimeout(
			response.json(),
			2_000,
			"wasm execution identity json",
			deadline,
		),
	).toEqual({
		executionIdentity: "wasm-under-bun",
	});
});

test("datagram echo via native WebTransport -> wasm server", async ({
	page,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	const result = await page.evaluate(
		async ({ url, h }) => {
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
				throw new Error("bounded browser helpers missing");
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const opts: WebTransportOptions = {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			};
			try {
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "wasm datagram ready");

				const text = "Datagram echo test!";
				const writer = (
					wt.datagrams.writable ??
					(
						wt.datagrams as unknown as DatagramsWithCreateWritable
					).createWritable()
				).getWriter();
				await withTimeout(
					writer.write(new TextEncoder().encode(text)),
					5000,
					"echo write",
				);
				writer.releaseLock();

				const reader = wt.datagrams.readable.getReader();
				const { value } = await readWithTimeout(
					reader,
					5000,
					"wasm interop datagram read",
				);
				await wt.close();
				return value ? Array.from(value as Uint8Array) : null;
			} catch (e: unknown) {
				return (e as Error).message;
			}
		},
		{ url: QUIC_URL, h: hashBase64 },
	);

	expect(result).toEqual(
		Array.from(new TextEncoder().encode("Datagram echo test!")),
	);
});

test("bidi stream echo via native WebTransport -> wasm server", async ({
	page,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	const result = await page.evaluate(
		async ({ url, h }) => {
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
				throw new Error("bounded browser helpers missing");
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const opts: WebTransportOptions = {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			};
			try {
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "wasm bidi ready");

				const stream = await withTimeout(
					wt.createBidirectionalStream(),
					5_000,
					"wasm bidi open",
				);
				const writer = stream.writable.getWriter();
				const reader = stream.readable.getReader();

				const text = "Hello WebTransport from Bun!";
				await withTimeout(
					writer.write(new TextEncoder().encode(text)),
					5_000,
					"wasm bidi write",
				);
				await withTimeout(writer.close(), 5_000, "wasm bidi close");

				const bytes = await globalThis.__wtReadEchoBytes(
					reader,
					new TextEncoder().encode(text).length,
				);
				wt.close();
				return bytes;
			} catch (e: unknown) {
				return (e as Error).message;
			}
		},
		{ url: QUIC_URL, h: hashBase64 },
	);

	expect(result).toEqual(
		Array.from(new TextEncoder().encode("Hello WebTransport from Bun!")),
	);
});

test("unidirectional stream echo via native WebTransport -> wasm server", async ({
	page,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	const result = await page.evaluate(
		async ({ url, h }) => {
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
				throw new Error("bounded browser helpers missing");
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const opts: WebTransportOptions = {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			};
			try {
				const wt = new WebTransport(url, opts);
				await withTimeout(wt.ready, 5_000, "wasm uni ready");

				const text = "Uni stream echo test!";
				const writable = await withTimeout(
					wt.createUnidirectionalStream(),
					5_000,
					"wasm uni open",
				);
				const writer = writable.getWriter();
				await withTimeout(
					writer.write(new TextEncoder().encode(text)),
					5_000,
					"wasm uni write",
				);
				await withTimeout(writer.close(), 5_000, "wasm uni close");

				const reader = wt.incomingUnidirectionalStreams.getReader();
				const { value: stream } = await readWithTimeout(
					reader,
					5000,
					"wasm interop incoming uni handle read",
				);
				if (!stream) throw new Error("No incoming uni stream");

				const streamReader = stream.getReader();
				const bytes = await globalThis.__wtReadEchoBytes(
					streamReader,
					new TextEncoder().encode(text).length,
				);
				wt.close();
				return bytes;
			} catch (e: unknown) {
				return (e as Error).message;
			}
		},
		{ url: QUIC_URL, h: hashBase64 },
	);

	expect(result).toEqual(
		Array.from(new TextEncoder().encode("Uni stream echo test!")),
	);
});

test("eight consecutive Chromium reconnects complete against the WASM server", async ({
	page,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();
	const result = await page.evaluate(
		async ({ url, h }) => {
			const withTimeout = async <T>(
				promise: Promise<T>,
				label: string,
			): Promise<T> => {
				let timer: ReturnType<typeof setTimeout> | undefined;
				try {
					return await Promise.race([
						promise,
						new Promise<never>((_, reject) => {
							timer = setTimeout(
								() => reject(new Error(`${label} timeout`)),
								5_000,
							);
						}),
					]);
				} finally {
					if (timer !== undefined) clearTimeout(timer);
				}
			};
			const value = Uint8Array.from(atob(h), (char) => char.charCodeAt(0));
			const attempts: Array<{ attempt: number; closed: boolean }> = [];
			for (let attempt = 1; attempt <= 8; attempt += 1) {
				const transport = new WebTransport(url, {
					serverCertificateHashes: [{ algorithm: "sha-256", value }],
				});
				await withTimeout(transport.ready, `ready ${attempt}`);
				transport.close({
					closeCode: 4400 + attempt,
					reason: "wasm-reconnect",
				});
				await withTimeout(transport.closed, `closed ${attempt}`);
				attempts.push({ attempt, closed: true });
			}
			return attempts;
		},
		{ url: QUIC_URL, h: hashBase64 },
	);
	expect(result).toEqual(
		Array.from({ length: 8 }, (_, index) => ({
			attempt: index + 1,
			closed: true,
		})),
	);
});

test("server close code and reason reach Chromium from the wasm server", async ({
	page,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	const result = await page.evaluate(
		async ({ url, h }) => {
			const withTimeout = (
				globalThis as typeof globalThis & {
					__wtWithTimeout?: <T>(
						promise: PromiseLike<T>,
						timeoutMs: number,
						label: string,
					) => Promise<T>;
				}
			).__wtWithTimeout;
			if (!withTimeout) throw new Error("bounded browser helpers missing");
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const wt = new WebTransport(url, {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			});
			await withTimeout(wt.ready, 5_000, "wasm close ready");
			const w = (
				wt.datagrams.writable ??
				(
					wt.datagrams as unknown as DatagramsWithCreateWritable
				).createWritable()
			).getWriter();
			await withTimeout(
				w.write(new TextEncoder().encode("__WT_CLOSE_4001__")),
				5000,
				"wasm close signal",
			);
			w.releaseLock();
			try {
				const info = await withTimeout(wt.closed, 5_000, "wasm close settled");
				return {
					closeCode: (info as { closeCode?: number })?.closeCode ?? null,
					reason: (info as { reason?: string })?.reason ?? null,
					error: null,
				};
			} catch (e) {
				return {
					closeCode: null,
					reason: null,
					error: (e as Error).message,
				};
			}
		},
		{ url: QUIC_URL, h: hashBase64 },
	);

	// The wasm backend's own WT_CLOSE_SESSION capsule, read by a real browser.
	expect(result.error).toBeNull();
	expect(result.closeCode).toBe(4001);
	expect(result.reason).toBe("interop-close");
});

test("more client streams than the server's session window all open", async ({
	page,
	browserName,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	// 450 is more than twice the default per-session window (200). A browser
	// that runs session flow control (WebKit on macOS 26) only finishes if the
	// server keeps granting stream credit as streams close; the others are
	// limited by QUIC alone.
	const WANT = 450;
	const result = await page.evaluate(
		async ({ url, h, want, allowCreditRetry }) => {
			const withTimeout = (
				globalThis as typeof globalThis & {
					__wtWithTimeout?: <T>(
						promise: PromiseLike<T>,
						timeoutMs: number,
						label: string,
					) => Promise<T>;
				}
			).__wtWithTimeout;
			if (!withTimeout) throw new Error("bounded browser helpers missing");
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const wt = new WebTransport(url, {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			});
			await withTimeout(wt.ready, 5_000, "past window ready");
			let opened = 0;
			let reopened = 0;
			let note = "complete";
			// Firefox 161 never resolves a createUnidirectionalStream() that had
			// to wait for QUIC stream credit, even once the credit has arrived;
			// a second call on the same session succeeds within milliseconds.
			// An open that does not resolve is abandoned and made again, a
			// bounded number of times.
			const open = async (label: string) => {
				for (let attempt = 0; ; attempt += 1) {
					try {
						return await withTimeout(
							wt.createUnidirectionalStream(),
							2_000,
							`${label} open`,
						);
					} catch (e) {
						if (
							!allowCreditRetry ||
							attempt === 2 ||
							!(e instanceof Error) ||
							e.message !== `timeout after 2000ms: ${label} open`
						)
							throw e;
						reopened += 1;
					}
				}
			};
			try {
				while (opened < want) {
					const label = `past window stream ${opened + 1}`;
					const writable = await open(label);
					const writer = writable.getWriter();
					// The marker tells the harness not to echo the stream back.
					await withTimeout(
						writer.write(new TextEncoder().encode("__WT_NOECHO__")),
						5_000,
						`${label} write`,
					);
					await withTimeout(writer.close(), 5_000, `${label} close`);
					opened += 1;
				}
			} catch (e) {
				note = (e as Error).message;
			}
			wt.close();
			return { opened, reopened, note };
		},
		{
			url: QUIC_URL,
			h: hashBase64,
			want: WANT,
			allowCreditRetry: browserName === "firefox",
		},
	);

	// Abandoned opens are only expected from Firefox; anywhere else one would
	// mean the server withheld stream credit.
	expect({ opened: result.opened, note: result.note }).toEqual({
		opened: 450,
		note: "complete",
	});
	if (browserName !== "firefox") expect(result.reopened).toBe(0);
});

test("stream reset code round-trips from the wasm server through the remap", async ({
	page,
	browserName,
}) => {
	await page.goto(HEALTH_URL);
	const hashBase64 = await fetchCertHash();

	// Same code as the native spec, and for the same reason: 211 sits just past
	// a multiple of the §4.4 mapping's 0x1e period.
	const RESET_CODE = 211;

	const result = await page.evaluate(
		async ({ url, h, code }) => {
			const readWithTimeout = (
				globalThis as typeof globalThis & {
					__wtReadWithTimeout?: <T>(
						reader: ReadableStreamDefaultReader<T>,
						timeoutMs: number,
						label: string,
					) => Promise<ReadableStreamReadResult<T>>;
				}
			).__wtReadWithTimeout;
			const withTimeout = (
				globalThis as typeof globalThis & {
					__wtWithTimeout?: <T>(
						promise: PromiseLike<T>,
						timeoutMs: number,
						label: string,
					) => Promise<T>;
				}
			).__wtWithTimeout;
			if (!readWithTimeout || !withTimeout) {
				throw new Error("bounded browser helpers missing");
			}
			const bin = Uint8Array.from(atob(h), (c) => c.charCodeAt(0));
			const wt = new WebTransport(url, {
				serverCertificateHashes: [{ algorithm: "sha-256", value: bin }],
			});
			await withTimeout(wt.ready, 5_000, "wasm reset ready");

			const incoming = wt.incomingUnidirectionalStreams.getReader();
			const w = (
				wt.datagrams.writable ??
				(
					wt.datagrams as unknown as DatagramsWithCreateWritable
				).createWritable()
			).getWriter();
			await withTimeout(
				w.write(new TextEncoder().encode(`__WT_RESET_${code}__`)),
				5000,
				"wasm reset signal",
			);

			const { value: stream } = await readWithTimeout(
				incoming,
				5_000,
				"wasm reset incoming uni",
			);
			if (!stream) return { errorName: null, streamErrorCode: null };
			// Chromium only delivers a reset for a stream it has already handed to
			// script, so ask the server to fire it now (see the harness).
			await withTimeout(
				w.write(new TextEncoder().encode("__WT_RESET_FIRE__")),
				5000,
				"wasm reset fire",
			);
			w.releaseLock();

			const reader = (stream as ReadableStream<Uint8Array>).getReader();
			try {
				for (;;) {
					const { done } = await readWithTimeout(
						reader,
						5_000,
						"wasm reset read",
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
		{ url: QUIC_URL, h: hashBase64, code: RESET_CODE },
	);

	expect(result?.errorName).toBe("WebTransportError");
	// WebKit 27.2 reports 0 for a reset that Chromium and Firefox read as the
	// code sent, against both servers. Pinned here so an engine that starts
	// reporting the code shows up when Playwright is next upgraded.
	expect(result?.streamErrorCode).toBe(
		browserName === "webkit" ? 0 : RESET_CODE,
	);
});
