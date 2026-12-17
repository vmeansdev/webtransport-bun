/**
 * Installed browser -> wasm server interop: the Safari, Firefox or Chrome on
 * this machine, not a Playwright build of its engine.
 *
 * The browser is opened on a local page that runs the same checks as
 * tests-wasm/wasm-server.spec.ts and posts the results back, plus two checks
 * the spec cannot make: the server opens 150 uni streams and pushes 24 MiB,
 * both past what Safari announces (100 streams, 8 MiB). The browser must
 * still receive all of it with the session intact, which shows that the
 * server may exceed the announced limits and that flow control interoperates
 * in both directions. No WebDriver: `safaridriver` needs "Allow Remote Automation", a system setting, while
 * `open -a Safari` needs nothing. Firefox and Chrome run headless on a
 * throwaway profile, so a browser the user has open is left alone.
 *
 * Usage: bun run installed-browser-wasm.ts safari|firefox|chrome
 *        (after `bun run build:wasm` at the repo root)
 *        FIREFOX_BIN / CHROME_BIN override the binaries.
 */

import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	matchesInstalledBrowser,
	validInstalledOutcome,
} from "./installed-browser-proof.ts";

const HEALTH_URL = "http://127.0.0.1:4436";
const QUIC_URL = "https://127.0.0.1:4435";
const PAGE_PORT = 4437;
const SERVER_START_MS = 30_000;
// Nine checks, each bounded to 60 s in the page; they normally finish in well
// under a minute, so this only has to outlast a slow run, not the sum of bounds.
const RESULT_MS = 180_000;
const RESET_CODE = 211;

type Outcome = { ok: boolean; got: unknown };
type Report = {
	userAgent: string;
	hasWebTransport: boolean;
	checks: Record<string, Outcome>;
};

/** Runs in the browser. Kept dependency-free: it is serialized into the page. */
async function runInPage(
	quicUrl: string,
	hashBase64: string,
	resetCode: number,
	resetCodeMayBeZero: boolean,
	allowCreditRetry: boolean,
): Promise<Report> {
	class Deadline extends Error {}
	const bounded = <T>(
		promise: PromiseLike<T>,
		label: string,
		ms = 5_000,
	): Promise<T> => {
		let timer: ReturnType<typeof setTimeout> | undefined;
		return Promise.race([
			promise,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => reject(new Deadline(`${label} timeout`)), ms);
			}),
		]).finally(() => clearTimeout(timer));
	};
	const encode = (text: string) => new TextEncoder().encode(text);
	const decode = (bytes: Uint8Array | undefined) =>
		bytes
			? new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes)
			: null;
	const echo = async (
		reader: ReadableStreamDefaultReader<Uint8Array>,
		expected: string,
	) => {
		const bytes = encode(expected);
		let offset = 0;
		for (;;) {
			const next = await bounded(reader.read(), "echo payload or FIN");
			if (next.done)
				return {
					ok: offset === bytes.length,
					got: decode(bytes.subarray(0, offset)),
				};
			if (!next.value.length || next.value.length > bytes.length - offset)
				throw Error("empty or oversized echo");
			for (const byte of next.value)
				if (byte !== bytes[offset++]) throw Error("invalid echo byte");
		}
	};
	const hash = Uint8Array.from(atob(hashBase64), (c) => c.charCodeAt(0));
	const connect = async (label: string) => {
		const wt = new WebTransport(quicUrl, {
			serverCertificateHashes: [{ algorithm: "sha-256", value: hash }],
		});
		await bounded(wt.ready, `${label} ready`);
		return wt;
	};
	// Safari offers only createWritable(); Firefox still has `writable`.
	const datagramWriter = (wt: WebTransport) =>
		(
			wt.datagrams.writable ??
			(
				wt.datagrams as unknown as {
					createWritable(): WritableStream<Uint8Array>;
				}
			).createWritable()
		).getWriter();

	const checks: Record<string, () => Promise<Outcome>> = {
		async datagramEcho() {
			const wt = await connect("datagram");
			const writer = datagramWriter(wt);
			const read = wt.datagrams.readable.getReader().read();
			// Datagrams are unreliable and one was lost on a CI runner, so the
			// same payload is sent again until its echo arrives.
			let value: Uint8Array | undefined;
			for (let attempt = 0; attempt < 10 && !value; attempt += 1) {
				await bounded(
					writer.write(encode("Datagram echo test!")),
					"datagram write",
				);
				value = await Promise.race([
					read.then((result) => result.value),
					new Promise<undefined>((resolve) => setTimeout(resolve, 500)),
				]);
			}
			wt.close();
			const got = decode(value);
			return { ok: got === "Datagram echo test!", got };
		},
		async bidiEcho() {
			const wt = await connect("bidi");
			const stream = await bounded(wt.createBidirectionalStream(), "bidi open");
			const writer = stream.writable.getWriter();
			await bounded(
				writer.write(encode("Hello WebTransport from Bun!")),
				"bidi write",
			);
			await bounded(writer.close(), "bidi close");
			try {
				return await echo(
					stream.readable.getReader(),
					"Hello WebTransport from Bun!",
				);
			} finally {
				wt.close();
			}
		},
		async uniEcho() {
			const wt = await connect("uni");
			const writable = await bounded(
				wt.createUnidirectionalStream(),
				"uni open",
			);
			const writer = writable.getWriter();
			await bounded(writer.write(encode("Uni stream echo test!")), "uni write");
			await bounded(writer.close(), "uni close");
			const { value: stream } = await bounded(
				wt.incomingUnidirectionalStreams.getReader().read(),
				"incoming uni",
			);
			try {
				if (!stream) return { ok: false, got: "no incoming uni stream" };
				return await echo(
					(stream as ReadableStream<Uint8Array>).getReader(),
					"Uni stream echo test!",
				);
			} finally {
				wt.close();
			}
		},
		async reconnects() {
			let completed = 0;
			for (let attempt = 1; attempt <= 8; attempt += 1) {
				const wt = await connect(`reconnect ${attempt}`);
				wt.close({ closeCode: 4400 + attempt, reason: "wasm-reconnect" });
				await bounded(wt.closed, `closed ${attempt}`);
				completed += 1;
			}
			return { ok: completed === 8, got: completed };
		},
		async serverClose() {
			const wt = await connect("server close");
			const writer = datagramWriter(wt);
			await bounded(
				writer.write(encode("__WT_CLOSE_4001__")),
				"close signal write",
			);
			writer.releaseLock();
			const info = await bounded(wt.closed, "server close settled");
			const got = { closeCode: info.closeCode, reason: info.reason };
			return {
				ok: got.closeCode === 4001 && got.reason === "interop-close",
				got,
			};
		},
		async streamReset() {
			const wt = await connect("reset");
			try {
				// A lost control datagram would test delivery instead of RESET_STREAM.
				const signal = async (command: string) => {
					const out = await bounded<WritableStream<Uint8Array>>(
						wt.createUnidirectionalStream(),
						"reset signal open",
					);
					const writer = out.getWriter();
					try {
						await bounded(
							writer.write(encode(`__WT_CONTROL__${command}`)),
							"reset signal write",
						);
						await bounded(writer.close(), "reset signal FIN");
					} finally {
						writer.releaseLock();
					}
				};
				const incoming = wt.incomingUnidirectionalStreams.getReader();
				await signal(`__WT_RESET_${resetCode}__`);
				const { value: stream } = await bounded(incoming.read(), "reset uni");
				if (!stream) return { ok: false, got: "no incoming uni stream" };
				// Fire only once the browser owns the stream.
				await signal("__WT_RESET_FIRE__");
				const reader = (stream as ReadableStream<Uint8Array>).getReader();
				let got: { errorName: unknown; streamErrorCode: unknown };
				try {
					for (;;) {
						const { done } = await bounded(reader.read(), "reset read");
						if (done) {
							got = { errorName: "closed", streamErrorCode: null };
							break;
						}
					}
				} catch (e) {
					const err = e as { name?: string; streamErrorCode?: number };
					got = {
						errorName: err?.name ?? null,
						streamErrorCode: err?.streamErrorCode ?? null,
					};
				}

				// WebKit reports 0 for the code Chromium and Firefox read as sent; the
				// Playwright WebKit spec pins the same thing.
				return {
					ok:
						got.errorName === "WebTransportError" &&
						(got.streamErrorCode === resetCode ||
							(resetCodeMayBeZero && got.streamErrorCode === 0)),
					got,
				};
			} finally {
				wt.close();
			}
		},

		// More client-opened streams than the server's per-session window (200):
		// a browser that runs session flow control (Safari on macOS 26) can only
		// finish if the server keeps granting credit as streams close.
		async clientStreamsPastWindow() {
			const want = 450;
			const wt = await connect("past window");
			let opened = 0;
			let reopened = 0;
			let note = "complete";
			// Firefox 161 never resolves a createUnidirectionalStream() that had
			// to wait for QUIC stream credit, even once the credit has arrived:
			// a second call on the same session then succeeds within
			// milliseconds. So an open that does not resolve is abandoned and
			// made again, a bounded number of times, and the count is reported.
			const open = async (label: string) => {
				for (let attempt = 0; ; attempt += 1) {
					try {
						return await bounded(wt.createUnidirectionalStream(), label, 2_000);
					} catch (e) {
						if (!allowCreditRetry || !(e instanceof Deadline) || attempt === 2)
							throw e;
						reopened += 1;
					}
				}
			};
			try {
				while (opened < want) {
					const writable = await open(`uni open ${opened + 1}`);
					const writer = writable.getWriter();
					await bounded(
						writer.write(encode("__WT_NOECHO__")),
						`uni write ${opened + 1}`,
					);
					await bounded(writer.close(), `uni close ${opened + 1}`);
					opened += 1;
				}
			} catch (e) {
				note = String(e);
			}
			wt.close();
			// Abandoned opens are only expected from Firefox; anywhere else one
			// would mean the server withheld stream credit.

			return {
				ok: opened === want && (reopened === 0 || allowCreditRetry),
				got: { opened, want, reopened, note },
			};
		},

		// The server may go past the limits Safari announces (100 streams, 8 MiB)
		// without the session being torn down, and credit flows both ways: the
		// browser's reads release the server's QUIC credit, the server's grants
		// let the browser keep receiving. Neither check is an echo; the client
		// only counts what arrives.
		async serverUniBurst() {
			const want = 150;
			const wt = await connect("uni burst");
			const incoming = wt.incomingUnidirectionalStreams.getReader();
			const writer = datagramWriter(wt);
			await bounded(
				writer.write(encode(`__WT_UNI_BURST_${want}__`)),
				"burst signal write",
			);
			let got = 0;
			let note = "complete";
			try {
				while (got < want) {
					const { value: stream, done } = await bounded(
						incoming.read(),
						`uni ${got + 1}`,
					);
					if (done || !stream) {
						note = "incoming streams ended";
						break;
					}
					const reader = (stream as ReadableStream<Uint8Array>).getReader();
					for (;;) {
						const part = await bounded(reader.read(), `uni ${got + 1} body`);
						if (part.done) break;
					}
					got += 1;
				}
			} catch (e) {
				note = String(e);
			}
			wt.close();
			return {
				ok: got === want && note === "complete",
				got: { got, want, note },
			};
		},
		async serverPush() {
			const want = 24 * 1024 * 1024;
			const wt = await connect("push");
			const incoming = wt.incomingUnidirectionalStreams.getReader();
			const writer = datagramWriter(wt);
			await bounded(
				writer.write(encode(`__WT_PUSH_${want}__`)),
				"push signal write",
			);
			let got = 0;
			let note = "complete";
			try {
				const { value: stream } = await bounded(incoming.read(), "push stream");
				if (!stream) throw new Error("no push stream");
				const reader = (stream as ReadableStream<Uint8Array>).getReader();
				for (;;) {
					const part = await bounded(reader.read(), `push at ${got}`);
					if (part.done) break;
					got += part.value.length;
					if (got > want) throw Error("oversized server push");
				}
			} catch (e) {
				note = String(e);
			}
			wt.close();
			return {
				ok: got === want && note === "complete",
				got: { got, want, note },
			};
		},
	};

	const report: Report = {
		userAgent: navigator.userAgent,
		hasWebTransport: typeof WebTransport === "function",
		checks: {},
	};
	if (!report.hasWebTransport) return report;
	for (const [name, check] of Object.entries(checks)) {
		try {
			// Bounded as a whole too, so one stalled step cannot hold the report.
			report.checks[name] = await bounded(check(), name, 60_000);
		} catch (e) {
			const err = e as { name?: string; message?: string };
			report.checks[name] = {
				ok: false,
				got: `${err?.name}: ${err?.message}`,
			};
		}
	}
	return report;
}

const EXPECTED_CHECKS = [
	"datagramEcho",
	"bidiEcho",
	"uniEcho",
	"reconnects",
	"serverClose",
	"streamReset",
	"clientStreamsPastWindow",
	"serverUniBurst",
	"serverPush",
];

const browser = process.argv[2];
if (browser !== "safari" && browser !== "firefox" && browser !== "chrome") {
	console.error(
		"usage: bun run installed-browser-wasm.ts safari|firefox|chrome",
	);
	process.exit(2);
}
const tag = `${browser}-wasm`;
const firefoxBin =
	process.env.FIREFOX_BIN ?? "/Applications/Firefox.app/Contents/MacOS/firefox";
if (browser === "safari" && process.platform !== "darwin") {
	console.error(`${tag}: Safari only exists on macOS`);
	process.exit(1);
}
const chromeBin =
	process.env.CHROME_BIN ??
	"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
if (browser === "firefox" && !existsSync(firefoxBin)) {
	console.error(`${tag}: no Firefox at ${firefoxBin} (set FIREFOX_BIN)`);
	process.exit(1);
}
if (browser === "chrome" && !existsSync(chromeBin)) {
	console.error(`${tag}: no Chrome at ${chromeBin} (set CHROME_BIN)`);
	process.exit(1);
}

/** Opens `url` in the browser; the returned function closes what it started. */
async function openBrowser(url: string): Promise<() => Promise<void>> {
	if (browser === "safari") {
		const opened = Bun.spawn(["open", "-a", "Safari", url], {
			stdout: "inherit",
			stderr: "inherit",
		});
		if ((await opened.exited) !== 0) throw new Error("could not open Safari");
		// The tab stays: closing it would need an automation permission.
		return async () => {};
	}
	if (browser === "chrome") {
		const profile = await mkdtemp(join(tmpdir(), "wt-chrome-profile-"));
		// No flag relaxes certificate checks: the page pins the server's
		// certificate with serverCertificateHashes, as a real application would.
		const chrome = Bun.spawn(
			[
				chromeBin,
				"--headless=new",
				`--user-data-dir=${profile}`,
				"--no-first-run",
				"--no-default-browser-check",
				"--disable-background-networking",
				url,
			],
			{ stdout: "ignore", stderr: "ignore" },
		);
		return async () => {
			chrome.kill();
			await Promise.race([chrome.exited, Bun.sleep(5_000)]);
			await rm(profile, { recursive: true, force: true });
		};
	}
	const profile = await mkdtemp(join(tmpdir(), "wt-firefox-profile-"));
	// A first run otherwise opens welcome pages and asks to be the default.
	await writeFile(
		join(profile, "user.js"),
		[
			'user_pref("browser.shell.checkDefaultBrowser", false);',
			'user_pref("browser.aboutwelcome.enabled", false);',
			'user_pref("datareporting.policy.dataSubmissionEnabled", false);',
			'user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);',
			'user_pref("app.update.enabled", false);',
			"",
		].join("\n"),
	);
	const firefox = Bun.spawn(
		[
			firefoxBin,
			"-headless",
			"-no-remote",
			"-new-instance",
			"-profile",
			profile,
			url,
		],
		{ stdout: "ignore", stderr: "ignore" },
	);
	return async () => {
		firefox.kill();
		await Promise.race([firefox.exited, Bun.sleep(5_000)]);
		await rm(profile, { recursive: true, force: true });
	};
}

const server = Bun.spawn(["bun", "run", "wasm-server.ts"], {
	cwd: import.meta.dir,
	env: { ...process.env, WT_IDLE_TIMEOUT_MS: "60000" },
	stdout: "inherit",
	stderr: "inherit",
});

let exitCode = 1;
let page: ReturnType<typeof Bun.serve> | undefined;
let closeBrowser: () => Promise<void> = async () => {};
try {
	let hashBase64: string | undefined;
	const startDeadline = Date.now() + SERVER_START_MS;
	while (!hashBase64 && Date.now() < startDeadline) {
		try {
			const res = await fetch(`${HEALTH_URL}/cert-hash`, {
				signal: AbortSignal.timeout(1_000),
			});
			if (!res.ok) throw Error("failed WASM health request");
			const body = (await res.json()) as {
				hashBase64?: string;
				executionIdentity?: string;
			};
			if (body.executionIdentity !== "wasm-under-bun") {
				throw new Error(`wrong execution identity: ${body.executionIdentity}`);
			}
			hashBase64 = body.hashBase64;
		} catch {
			await Bun.sleep(200);
		}
	}
	if (!hashBase64) throw new Error("wasm server did not report a cert hash");

	const route = "/result/" + crypto.randomUUID();
	const html = `<!doctype html><meta charset="utf-8"><title>${browser} wasm interop</title>
<pre id="out">running</pre>
<script>
(${runInPage.toString()})(${JSON.stringify(QUIC_URL)}, ${JSON.stringify(hashBase64)}, ${RESET_CODE}, ${browser === "safari"}, ${browser === "firefox"})
	.catch((e) => ({ userAgent: navigator.userAgent, hasWebTransport: false, checks: {}, error: String(e) }))
	.then((report) => {
		document.getElementById("out").textContent = JSON.stringify(report, null, 1);
		return fetch(${JSON.stringify(route)}, { method: "POST", body: JSON.stringify(report) });
	});
</script>`;

	let deliver: (report: Report) => void = () => {};
	const delivered = new Promise<Report>((resolve) => {
		deliver = resolve;
	});
	page = Bun.serve({
		hostname: "127.0.0.1",
		port: PAGE_PORT,
		async fetch(req) {
			if (req.method === "POST" && new URL(req.url).pathname === route) {
				deliver((await req.json()) as Report);
				return new Response("ok");
			}
			return new Response(html, {
				headers: { "content-type": "text/html; charset=utf-8" },
			});
		},
	});

	closeBrowser = await openBrowser(`http://127.0.0.1:${PAGE_PORT}/`);

	const report = await Promise.race([
		delivered,
		Bun.sleep(RESULT_MS).then(() => {
			throw new Error(`${browser} posted no result within ${RESULT_MS} ms`);
		}),
	]);

	console.log(`${tag}: ${report.userAgent}`);
	if (!matchesInstalledBrowser(browser, report.userAgent))
		throw Error("Unexpected installed browser identity");
	if (report.hasWebTransport !== true) {
		throw new Error(
			browser === "safari"
				? "this Safari has no WebTransport (needs Safari 26.4+)"
				: `this ${browser} has no WebTransport`,
		);
	}
	let failed = 0;
	for (const name of EXPECTED_CHECKS) {
		const outcome = report.checks[name];
		const ok = validInstalledOutcome(browser, name, outcome);
		if (!ok) failed += 1;
		console.log(
			`  ${ok ? "PASS" : "FAIL"} ${name} ${JSON.stringify(outcome?.got ?? "not run")}`,
		);
	}
	console.log(
		`${tag}: ${EXPECTED_CHECKS.length - failed} passed, ${failed} failed`,
	);
	exitCode = failed === 0 ? 0 : 1;
} catch (e) {
	console.error(`${tag}: ${(e as Error).message}`);
} finally {
	await closeBrowser();
	page?.stop(true);
	server.kill();
}
process.exit(exitCode);
