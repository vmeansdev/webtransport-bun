import { expect, test } from "bun:test";
import {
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
