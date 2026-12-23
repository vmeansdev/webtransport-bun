import { expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runInNewContext } from "node:vm";
import {
	cleanupFixtures,
	finishFixture,
	installedCertHash,
	launchProfile,
	matchesInstalledBrowser,
	validInstalledOutcome,
} from "../installed-browser-proof.ts";

test("installed browser fixture refuses shortened workloads and aborted transfers", () => {
	const push = {
		ok: true,
		got: { note: "complete", want: 24 * 1024 * 1024, got: 24 * 1024 * 1024 },
	};
	expect(validInstalledOutcome("chrome", "serverPush", push)).toBe(true);
	expect(
		validInstalledOutcome("chrome", "serverPush", {
			ok: true,
			got: { ...push.got, want: push.got.want - 1 },
		}),
		"bulk request is exact independently of received bytes",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "serverPush", {
			ok: true,
			got: { ...push.got, note: "Error: reset" },
		}),
		"bulk FIN is required",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "serverPush", {
			ok: true,
			got: { note: "complete", got: 1024, want: 1024 },
		}),
		"bulk size is independent",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "serverPush", {
			ok: true,
			got: { ...push.got, got: push.got.got - 1 },
		}),
		"bulk count is exact",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "serverPush", { ok: false, got: push.got }),
		"browser verdict is required",
	).toBe(false);
	const burst = { ok: true, got: { note: "complete", want: 150, got: 150 } };
	expect(validInstalledOutcome("safari", "serverUniBurst", burst)).toBe(true);
	expect(
		validInstalledOutcome("safari", "serverUniBurst", {
			ok: true,
			got: { note: "complete", want: 1, got: 1 },
		}),
		"burst size is independent",
	).toBe(false);
	const claim = {
		ok: true,
		got: { note: "complete", want: 450, opened: 450, reopened: 0 },
	};
	expect(
		validInstalledOutcome("chrome", "clientStreamsPastWindow", claim),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "clientStreamsPastWindow", {
			ok: true,
			got: { ...claim.got, want: 100, opened: 100 },
		}),
		"stream target is independent",
	).toBe(false);
	const retry = { ok: true, got: { ...claim.got, reopened: 1 } };
	expect(
		validInstalledOutcome("firefox", "clientStreamsPastWindow", retry),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "clientStreamsPastWindow", retry),
		"Chrome never retries",
	).toBe(false);
	expect(
		validInstalledOutcome("firefox", "clientStreamsPastWindow", {
			ok: true,
			got: { ...claim.got, reopened: 901 },
		}),
		"Firefox retries are bounded",
	).toBe(false);
});

test("installed browser fixture binds the expected browser and returned values", () => {
	const safari = "Version/26.4 Safari/605.1.15";
	const chrome = "HeadlessChrome/147.0.0.0 Safari/537.36";
	expect(matchesInstalledBrowser("chrome", chrome)).toBe(true);
	expect(matchesInstalledBrowser("safari", safari)).toBe(true);
	expect(
		matchesInstalledBrowser("firefox", "Gecko/20100101 Firefox/161.0"),
	).toBe(true);
	expect(
		matchesInstalledBrowser("safari", chrome),
		"Chrome shares Safari token",
	).toBe(false);
	expect(matchesInstalledBrowser("chrome", safari)).toBe(false);
	expect(
		validInstalledOutcome("safari", "streamReset", {
			ok: true,
			got: { errorName: "WebTransportError", streamErrorCode: 0 },
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("firefox", "streamReset", {
			ok: true,
			got: { errorName: "WebTransportError", streamErrorCode: 0 },
		}),
		"reset zero is Safari only",
	).toBe(false);
	expect(
		validInstalledOutcome("firefox", "streamReset", {
			ok: true,
			got: { errorName: "WebTransportError", streamErrorCode: 211 },
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "serverClose", {
			ok: true,
			got: { closeCode: 4001, reason: "interop-close" },
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "serverClose", {
			ok: true,
			got: { closeCode: "4001", reason: "interop-close" },
		}),
		"close code must be a number",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "datagramEcho", {
			ok: true,
			got: "Datagram echo test!",
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("safari", "bidiEcho", {
			ok: true,
			got: "Hello WebTransport from Bun!",
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "uniEcho", {
			ok: true,
			got: "Uni stream echo test!",
		}),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "uniEcho", {
			ok: true,
			got: "Uni stream echo test!x",
		}),
		"trailing echo data fails",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "reconnects", { ok: true, got: 8 }),
	).toBe(true);
	expect(
		validInstalledOutcome("chrome", "reconnects", { ok: true, got: 7 }),
		"all reconnects required",
	).toBe(false);
	expect(validInstalledOutcome("chrome", "serverPush", undefined)).toBe(false);
});

test("installed WASM health proves the launched fixture and complete pin", () => {
	const hashBase64 = Buffer.alloc(32, 42).toString("base64");
	const good = {
		executionIdentity: "wasm-under-bun",
		instance: "fresh",
		hashBase64,
	};
	expect(installedCertHash(good, "fresh")).toBe(hashBase64);
	expect(
		() => installedCertHash({ ...good, executionIdentity: "native" }, "fresh"),
		"different engine",
	).toThrow("wrong WASM execution identity");
	expect(() => installedCertHash(good, "next"), "stale ready server").toThrow(
		"wrong WASM server instance",
	);
	expect(
		() =>
			installedCertHash(
				{ ...good, hashBase64: Buffer.alloc(33).toString("base64") },
				"fresh",
			),
		"wrong digest width",
	).toThrow("invalid WASM certificate pin");
	expect(
		() =>
			installedCertHash(
				{ ...good, hashBase64: hashBase64.slice(0, -2) + "p=" },
				"fresh",
			),
		"noncanonical pin",
	).toThrow("invalid WASM certificate pin");
});

test("installed fixture lifecycle rejects crashes and unconfirmed shutdown", async () => {
	const signals: (number | NodeJS.Signals | undefined)[] = [];
	const sent: string[] = [];
	const child = {
		send: (msg: string) => {
			sent.push(msg);
		},
		exitCode: null,
		signalCode: null,
		exited: Promise.resolve(0),
		kill: (signal?: number | NodeJS.Signals) => {
			signals.push(signal);
		},
	};
	await expect(
		finishFixture(child, "server", 100, "linux"),
	).resolves.toBeUndefined();
	expect(sent, "graceful server stop").toEqual(["stop-installed-wasm"]);
	expect(signals, "graceful IPC uses no signals").toEqual([]);
	await expect(
		finishFixture({ ...child, exitCode: 0 }, "server"),
		"server already gone",
	).rejects.toThrow("exited before cleanup");
	await expect(
		finishFixture({ ...child, signalCode: "SIGTERM" }, "browser"),
		"browser terminated early",
	).rejects.toThrow("exited before cleanup");
	await expect(
		finishFixture({ ...child, exited: Promise.resolve(1) }, "server"),
		"server teardown failure",
	).rejects.toThrow("server exited with 1");
	const pending = Promise.withResolvers<number>();
	try {
		await expect(
			finishFixture(
				{
					...child,
					exited: pending.promise,
					kill(signal) {
						if (signal === "SIGKILL") pending.resolve(137);
					},
				},
				"open",
				10,
				"darwin",
			),
			"timeout remains failure after reaping",
		).rejects.toThrow("open exit timed out");
	} finally {
		pending.resolve(137);
	}
	signals.length = 0;
	const stuck = Promise.withResolvers<number>();
	try {
		await expect(
			finishFixture(
				{ ...child, exited: stuck.promise },
				"browser",
				10,
				"linux",
			),
			"force kill requires reaping",
		).rejects.toThrow("browser did not exit after force kill");
		expect(signals, "bounded escalation").toEqual([undefined, "SIGKILL"]);
	} finally {
		stuck.resolve(137);
	}
	const cleaned: string[] = [];
	await expect(
		cleanupFixtures([
			() => {
				throw Error("browser failed");
			},
			async () => {
				cleaned.push("page");
			},
			() => {
				cleaned.push("server");
			},
		]),
		"cleanup errors cannot pass",
	).rejects.toThrow("browser failed");
	expect(cleaned.sort(), "remaining fixture cleanup").toEqual([
		"page",
		"server",
	]);
});

test("installed launch always reclaims failed throwaway profiles", async () => {
	const root = await mkdtemp(join(tmpdir(), "wt-install-test-"));
	try {
		const chrome = await mkdtemp(join(root, "chrome-"));
		await expect(
			launchProfile(chrome, () => {
				throw Error("spawn failed");
			}),
		).rejects.toThrow("spawn failed");
		expect(existsSync(chrome), "synchronous failure removes directory").toBe(
			false,
		);
		const firefox = await mkdtemp(join(root, "firefox-"));
		await expect(
			launchProfile(firefox, async () => {
				await writeFile(join(firefox, "user.js"), "test");
				throw Error("profile failed");
			}),
		).rejects.toThrow("profile failed");
		expect(existsSync(firefox), "async setup failure removes profile").toBe(
			false,
		);
		const healthy = await mkdtemp(join(root, "live-"));
		const child = {
			exitCode: null as number | null,
			signalCode: null,
			send() {},
			kill() {
				this.exitCode = 0;
			},
			exited: Promise.resolve(0),
		};
		const cleanup = await launchProfile(healthy, () => child);
		expect(existsSync(healthy), "live profile survives launch").toBe(true);
		await cleanup();
		expect(existsSync(healthy), "confirmed exit removes profile").toBe(false);
	} finally {
		await rm(root, { recursive: true, force: true });
	}
});

test("installed Windows shutdown avoids POSIX signals even on broken IPC", async () => {
	const sent: string[] = [],
		signals: unknown[] = [];
	const child = {
		exitCode: null,
		signalCode: null,
		send(msg: string) {
			sent.push(msg);
		},
		kill(sig?: number | NodeJS.Signals) {
			signals.push(sig);
		},
		exited: Promise.resolve(0),
	};
	await finishFixture(child, "server", 100, "win32");
	expect(sent, "Windows shutdown uses IPC").toEqual(["stop-installed-wasm"]);
	expect(signals).toEqual([]);
	await expect(
		finishFixture(
			{
				...child,
				send() {
					throw Error("disconnected");
				},
			},
			"server",
			100,
			"win32",
		),
		"broken IPC cannot pass",
	).rejects.toThrow("shutdown request failed");
	expect(signals, "Windows fallback uses Bun process termination").toEqual([
		undefined,
	]);
});

test("installed server shutdown works through bun run IPC", async () => {
	const root = await mkdtemp(join(tmpdir(), "wt-install-child-"));
	try {
		const script = join(root, "fixture.ts");
		await writeFile(
			script,
			'process.on("message",m=>process.exit(m==="stop-installed-wasm"?0:2));setTimeout(()=>process.exit(3),3000);',
		);
		const child = Bun.spawn([process.execPath, "run", "fixture.ts"], {
			cwd: root,
			ipc() {},
			stdout: "ignore",
			stderr: "ignore",
		});
		await expect(finishFixture(child, "server", 1500)).resolves.toBeUndefined();
		expect(child.exitCode).toBe(0);
	} finally {
		await rm(root, { recursive: true, force: true });
	}
});

test("installed workload fields must independently prove completion", () => {
	const burst = (patch: Record<string, unknown>) =>
		validInstalledOutcome("safari", "serverUniBurst", {
			ok: true,
			got: { want: 150, got: 150, note: "complete", ...patch },
		});
	expect(burst({ got: 149 }), "missing incoming stream").toBe(false);
	expect(burst({ want: 149 }), "wrong burst request").toBe(false);
	expect(burst({ note: "reset" }), "interrupted burst").toBe(false);
	const credit = (patch: Record<string, unknown>) =>
		validInstalledOutcome("firefox", "clientStreamsPastWindow", {
			ok: true,
			got: { opened: 450, want: 450, note: "complete", reopened: 0, ...patch },
		});
	expect(credit({ opened: 449 }), "missing completed open").toBe(false);
	expect(credit({ want: 449 }), "wrong requested window").toBe(false);
	expect(credit({ note: "reset" }), "interrupted credit run").toBe(false);
	expect(credit({ reopened: 900 }), "two retries per stream allowed").toBe(
		true,
	);
	expect(credit({ reopened: -1 }), "negative retry count").toBe(false);
	expect(credit({ reopened: 1.5 }), "fractional retry count").toBe(false);
});

test("installed identity and outcome checks reject mixed or damaged evidence", () => {
	const safari = "Version/26.4 Safari/605.1.15";
	expect(
		matchesInstalledBrowser("safari", "Chrome/147.0 " + safari),
		"mixed Chrome",
	).toBe(false);
	expect(
		matchesInstalledBrowser("safari", "HeadlessChrome/147.0 " + safari),
		"mixed headless",
	).toBe(false);
	expect(
		matchesInstalledBrowser("chrome", "Chrome/147 Edg/147"),
		"Edge embeds Chrome",
	).toBe(false);
	expect(
		matchesInstalledBrowser("firefox", "Gecko/20100101"),
		"Gecko alone",
	).toBe(false);
	const reset = (errorName: string, streamErrorCode: number) =>
		validInstalledOutcome("firefox", "streamReset", {
			ok: true,
			got: { errorName, streamErrorCode },
		});
	expect(reset("WebTransportError", 210), "incorrect reset code").toBe(false);
	expect(reset("AbortError", 211), "incorrect reset type").toBe(false);
	expect(
		validInstalledOutcome("chrome", "serverClose", {
			ok: true,
			got: { closeCode: 4001, reason: "interop-closE" },
		}),
		"incorrect close reason",
	).toBe(false);
	expect(
		validInstalledOutcome("chrome", "datagramEcho", {
			ok: true,
			got: "Datagram echo test?",
		}),
		"last datagram byte",
	).toBe(false);
	expect(
		validInstalledOutcome("safari", "bidiEcho", {
			ok: true,
			got: "Hello WebTransport from Bun!x",
		}),
		"trailing bidi byte",
	).toBe(false);
});

test("installed profile survives shutdown request until exit evidence", async () => {
	const path = await mkdtemp(join(tmpdir(), "wt-install-pending-"));
	const exit = Promise.withResolvers<number>();
	const child = {
		exitCode: null as number | null,
		signalCode: null,
		send() {},
		exited: exit.promise,
		kill() {},
	};
	try {
		const stop = await launchProfile(path, () => child);
		let settled = false;
		const stopping = stop().finally(() => {
			settled = true;
		});
		try {
			await Bun.sleep(0);
			expect(settled, "profile cleanup returned before exit").toBe(false);
			expect(existsSync(path), "pending owner needs profile").toBe(true);
		} finally {
			child.exitCode = 0;
			exit.resolve(0);
			await stopping;
		}
		expect(existsSync(path), "confirmed owner release").toBe(false);
	} finally {
		exit.resolve(0);
		await rm(path, { recursive: true, force: true });
	}
});

// Execute the actual browser function without launching the CLI. Isolate its
// globals so the test cannot change timers or WebTransport for other cases.
async function pageProof(
	mode:
		| "ok"
		| "stalled"
		| "reject"
		| "retry"
		| "exhaust"
		| "write-stall"
		| "fin-stall"
		| "mid-close",
	firefox: boolean,
) {
	const source = await Bun.file(
		new URL("../installed-browser-wasm.ts", import.meta.url),
	).text();
	const page = source.slice(
		source.indexOf("async function runInPage("),
		source.indexOf("const EXPECTED_CHECKS"),
	);
	const script = new Bun.Transpiler({ loader: "ts" }).transformSync(page);
	let opens = 0,
		writes = 0,
		closes = 0,
		count = 0;
	const events: string[] = [];
	let settledReconnects = 0;
	const settledAtConstruction: number[] = [];
	const transactions: string[] = [];
	const blocked = () => new Promise<never>(() => {});
	class Transport {
		readonly ready = Promise.resolve();
		readonly index = ++count;
		constructor() {
			settledAtConstruction.push(settledReconnects);
		}
		close(info?: { closeCode: number; reason: string }) {
			if (info) events.push("close " + info.closeCode + " " + info.reason);
		}
		get closed() {
			const id = this.index - 3;
			if (mode === "stalled" && id === 8) return blocked();
			if (mode === "mid-close" && id === 4) return blocked();
			return Promise.resolve().then(() => {
				settledReconnects++;
				events.push("settled " + id);
				return {};
			});
		}
		async createUnidirectionalStream() {
			// The separate uni echo has no datagram writer or echo in this fixture.
			if (this.index === 3) throw Error("unrelated uni");
			opens++;
			if (mode === "reject" && opens === 1) throw Error("unrelated failure");
			if (mode === "exhaust" || (mode === "retry" && opens <= 2))
				return blocked();
			const id = opens;
			return {
				getWriter: () => ({
					write: async (bytes: Uint8Array) => {
						writes++;
						transactions.push(
							id +
								" write " +
								new TextDecoder("utf-8", {
									fatal: true,
									ignoreBOM: true,
								}).decode(bytes),
						);
						if (mode === "write-stall" && id === 450) return blocked();
					},
					close: async () => {
						closes++;
						transactions.push(id + " FIN");
						if (mode === "fin-stall" && id === 450) return blocked();
					},
				}),
			};
		}
	}
	// Expire only deliberately stalled operations, never the outer check.
	const result = (await runInNewContext(
		script + '\nrunInPage("https://example.test","AA==",211,false,firefox)',
		{
			WebTransport: Transport,
			firefox,
			navigator: { userAgent: "fixture" },
			atob,
			TextEncoder,
			TextDecoder,
			setTimeout(fn: () => void, ms: number) {
				return setTimeout(fn, ms === 60000 ? 1000 : 10);
			},
			clearTimeout,
		},
	)) as {
		checks: {
			reconnects: { ok: boolean; got: unknown };
			clientStreamsPastWindow: { ok: boolean; got: unknown };
		};
	};
	// Three echo checks run before reconnects and five unrelated checks follow.
	return {
		events,
		reconnectStarts: settledAtConstruction.slice(3, -5),
		transactions,
		opens,
		writes,
		closes,
		...result.checks,
	};
}

test("installed page waits for each closed promise before counting reconnects", async () => {
	const success = await pageProof("ok", false);
	expect(success.reconnects, "all closures completed").toEqual({
		ok: true,
		got: 8,
	});
	expect(success.events, "ordered close evidence").toEqual(
		Array.from({ length: 8 }, (_, i) => [
			"close " + (4401 + i) + " wasm-reconnect",
			"settled " + (i + 1),
		]).flat(),
	);
	expect(
		success.reconnectStarts,
		"prior closure settled before constructing successor",
	).toEqual([0, 1, 2, 3, 4, 5, 6, 7]);
	const stalled = await pageProof("stalled", false);
	expect(stalled.reconnects.ok, "pending final closure cannot count").toBe(
		false,
	);
	expect(String(stalled.reconnects.got), "specific closure deadline").toContain(
		"closed 8 timeout",
	);
});

test("installed page limits retries to stalled Firefox credit", async () => {
	const ok = await pageProof("retry", true);
	expect(ok.clientStreamsPastWindow, "two deadlines then success").toEqual({
		ok: true,
		got: { note: "complete", want: 450, opened: 450, reopened: 2 },
	});
	expect(
		[ok.opens, ok.writes, ok.closes],
		"finished all writable streams",
	).toEqual([452, 450, 450]);
	const failed = await pageProof("reject", true);
	expect(failed.opens, "ordinary failure never retried").toBe(1);
	expect(
		failed.clientStreamsPastWindow.ok,
		"ordinary failure cannot qualify",
	).toBe(false);
	const chrome = await pageProof("retry", false);
	expect(chrome.opens, "non Firefox deadline never retried").toBe(1);
	expect(
		chrome.clientStreamsPastWindow.ok,
		"Chrome deadline fails credit",
	).toBe(false);
	expect(
		chrome.clientStreamsPastWindow.got,
		"first Chrome open deadline",
	).toEqual({
		opened: 0,
		want: 450,
		reopened: 0,
		note: "Error: uni open 1 timeout",
	});
	expect([chrome.writes, chrome.closes]).toEqual([0, 0]);
	const exhausted = await pageProof("exhaust", true);
	expect(exhausted.opens, "three total attempts per stream").toBe(3);
	expect(
		exhausted.clientStreamsPastWindow.ok,
		"exhaustion cannot qualify",
	).toBe(false);
});

test("installed credit preserves each transaction and waits for final settlement", async () => {
	const success = await pageProof("retry", true);
	expect(
		success.transactions,
		"ordered marker and FIN on each granted stream",
	).toEqual(
		Array.from({ length: 450 }, (_, i) => [
			i + 3 + " write __WT_NOECHO__",
			i + 3 + " FIN",
		]).flat(),
	);
	const writing = await pageProof("write-stall", true);
	expect(
		writing.clientStreamsPastWindow,
		"pending write cannot earn stream credit",
	).toEqual({
		ok: false,
		got: {
			opened: 449,
			want: 450,
			reopened: 0,
			note: "Error: uni write 450 timeout",
		},
	});
	expect(
		[writing.opens, writing.writes, writing.closes],
		"no FIN after failed write",
	).toEqual([450, 450, 449]);
	const finishing = await pageProof("fin-stall", true);
	expect(
		finishing.clientStreamsPastWindow,
		"pending FIN cannot earn stream credit",
	).toEqual({
		ok: false,
		got: {
			opened: 449,
			want: 450,
			reopened: 0,
			note: "Error: uni close 450 timeout",
		},
	});
	expect(
		[finishing.opens, finishing.writes, finishing.closes],
		"no retry after FIN timeout",
	).toEqual([450, 450, 450]);
});

test("installed reconnect stops before replacing an unsettled owner", async () => {
	const mid = await pageProof("mid-close", false);
	expect(mid.reconnects.ok, "fourth reconnect stalled").toBe(false);
	expect(String(mid.reconnects.got), "intermediate close deadline").toContain(
		"closed 4 timeout",
	);
	expect(
		mid.reconnectStarts,
		"no replacement constructed after fourth timeout",
	).toEqual([0, 1, 2, 3]);
	expect(mid.events, "no fifth close after stalled fourth").toEqual([
		"close 4401 wasm-reconnect",
		"settled 1",
		"close 4402 wasm-reconnect",
		"settled 2",
		"close 4403 wasm-reconnect",
		"settled 3",
		"close 4404 wasm-reconnect",
	]);
});

test("installed cleanup awaits outstanding actions after a synchronous failure", async () => {
	const barrier = Promise.withResolvers<void>();
	let finished = false;
	const cleaning = cleanupFixtures([
		() => {
			throw Error("failed first");
		},
		async () => {
			await barrier.promise;
			throw Error("failed last");
		},
	])
		.then(
			() => "unexpected success",
			(error) => String(error),
		)
		.finally(() => {
			finished = true;
		});
	try {
		await Bun.sleep(0);
		expect(finished, "pending cleanup must delay rejection").toBe(false);
	} finally {
		barrier.resolve();
	}
	const reason = await cleaning;
	expect(reason, "first cleanup cause").toContain("failed first");
	expect(reason, "late cleanup cause").toContain("failed last");
});
