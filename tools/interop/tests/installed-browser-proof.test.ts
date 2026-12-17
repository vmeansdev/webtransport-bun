import { expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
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
	await expect(finishFixture(child, "server")).resolves.toBeUndefined();
	expect(sent, "graceful server stop").toEqual(["stop-installed-wasm"]);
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
		expect(signals.slice(-2), "bounded escalation").toEqual([
			undefined,
			"SIGKILL",
		]);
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
