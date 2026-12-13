/**
 * Canary and nightly channel versions (scripts/release-channel.ts).
 */
import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	channelOf,
	channelVersion,
} from "../../../../scripts/release-channel.ts";

import { stampedVersion } from "../../../../scripts/stamp-version-from-tag.ts";

const SHA = "0123456789abcdef0123456789abcdef01234567";
const DATE = new Date("2026-11-20T02:30:00Z");
const SCRIPT = join(
	import.meta.dir,
	"..",
	"..",
	"..",
	"..",
	"scripts",
	"release-channel.ts",
);

const valid = {
	base: "1.0.0",
	channel: "canary",
	commit: SHA,
	commitCount: 1412,
	date: DATE,
} as const;

describe("channelVersion", () => {
	it("orders canaries by commit count and nightlies by UTC date", () => {
		expect(channelVersion(valid)).toBe("1.0.0-canary.1412.g0123456");
		expect(channelVersion({ ...valid, channel: "nightly" })).toBe(
			"1.0.0-nightly.20261120.g0123456",
		);
	});

	it("sorts a later canary above an earlier one under semver", () => {
		const earlier = channelVersion({ ...valid, commitCount: 999 });
		const later = channelVersion({ ...valid, commitCount: 1000 });
		expect(Bun.semver.order(earlier, later)).toBe(-1);
		expect(Bun.semver.order(later, "1.0.0")).toBe(-1);
	});

	it("keeps an all-digit sha prefix a valid identifier", () => {
		const version = channelVersion({
			...valid,
			commit: "0123456000000000000000000000000000000000",
		});
		expect(version).toBe("1.0.0-canary.1412.g0123456");
		expect(Bun.semver.order(version, "1.0.0-canary.1412.g0123455")).toBe(1);
	});

	it("refuses a pre-release base, a short sha and a bad count", () => {
		expect(() => channelVersion({ ...valid, base: "1.0.0-rc.1" })).toThrow(
			/base version/,
		);
		expect(() => channelVersion({ ...valid, commit: "0123456" })).toThrow(
			/40-character/,
		);
		expect(() => channelVersion({ ...valid, commitCount: 0 })).toThrow(
			/positive integer/,
		);
		expect(() =>
			channelVersion({ ...valid, channel: "latest" as never }),
		).toThrow(/unknown channel/);
	});
});

describe("channelOf", () => {
	it("recognizes only channel-stamped versions", () => {
		expect(channelOf("1.0.0-canary.1412.g0123456")).toBe("canary");
		expect(channelOf("1.0.0-nightly.20261120.g0123456")).toBe("nightly");
		expect(channelOf("1.0.0")).toBeUndefined();
		expect(channelOf("1.0.0-rc.6")).toBeUndefined();
		expect(channelOf("1.0.0-canary.1412")).toBeUndefined();
	});
});

describe("canonical release identifiers", () => {
	it("requires an unpadded three-part release base in all paths", () => {
		for (const base of ["01.0.0", "1.00.0", "1.0.00", "1.0", "1.0.0+build"]) {
			expect(() => stampedVersion(`v${base}`, base)).toThrow(/base version/);
			expect(() => channelVersion({ ...valid, base })).toThrow(/base version/);
			expect(channelOf(`${base}-canary.1.gabcdef0`)).toBeUndefined();
		}
		expect(stampedVersion("v0.0.0", "0.0.0")).toBe("0.0.0");
	});

	it("rejects empty or padded numeric tag parts while preserving alphanumeric identifiers", () => {
		for (const suffix of [
			"rc.",
			"rc..1",
			"rc.01",
			"00",
			"01.beta",
			"beta.000.2",
			".1",
			"rc.1+build",
			"-bad",
		]) {
			expect(() => stampedVersion(`v1.0.0-${suffix}`, "1.0.0")).toThrow(
				/neither/,
			);
		}
		for (const suffix of ["rc.0", "0.0", "01a.2-rc", "alpha-beta.00x"]) {
			expect(stampedVersion(`v1.0.0-${suffix}`, "1.0.0")).toBe(
				`1.0.0-${suffix}`,
			);
		}
	});

	it("recognizes exactly positive safe canary counts and seven lowercase hash digits", () => {
		for (const commitCount of [1, Number.MAX_SAFE_INTEGER]) {
			const version = channelVersion({ ...valid, commitCount });
			expect(version).toBe(`1.0.0-canary.${commitCount}.g0123456`);
			expect(channelOf(version)).toBe("canary");
		}
		for (const commitCount of [1.5, -1, Number.MAX_SAFE_INTEGER + 1])
			expect(() => channelVersion({ ...valid, commitCount })).toThrow(
				/positive integer/,
			);
		for (const count of ["0", "01", "-1", "1.5", "9007199254740992"])
			expect(channelOf(`1.0.0-canary.${count}.g0123456`)).toBeUndefined();
		for (const sha of ["abcdef", "abcdef00", "ABCDEF0", "g123456"])
			expect(channelOf(`1.0.0-canary.1.g${sha}`)).toBeUndefined();
	});

	it("round trips valid UTC calendar days, including leap days and year bounds", () => {
		for (const [iso, day] of [
			["1000-01-01T00:00:00Z", "10000101"],
			["2000-02-29T12:00:00Z", "20000229"],
			["2024-03-01T01:00:00+02:00", "20240229"],
			["9999-12-31T23:59:59Z", "99991231"],
		] as const) {
			const version = channelVersion({
				...valid,
				channel: "nightly",
				date: new Date(iso),
			});
			expect(version).toBe(`1.0.0-nightly.${day}.g0123456`);
			expect(channelOf(version)).toBe("nightly");
		}
	});

	it("rejects invalid nightly days and dates outside the four-digit UTC year range", () => {
		for (const day of [
			"1",
			"09991231",
			"100000101",
			"19000229",
			"20260229",
			"20260431",
			"20260015",
			"20261301",
			"20240100",
			"20240132",
		])
			expect(channelOf(`1.0.0-nightly.${day}.g0123456`)).toBeUndefined();
		for (const date of [
			new Date(Number.NaN),
			new Date("0999-12-31T23:59:59Z"),
			new Date("+010000-01-01T00:00:00Z"),
		])
			expect(() =>
				channelVersion({ ...valid, channel: "nightly", date }),
			).toThrow(/build date/);
	});
});

describe("release-channel CLI", () => {
	it("prints a version for HEAD without touching package.json", () => {
		const manifest = join(import.meta.dir, "../../package.json");
		const original = readFileSync(manifest, "utf8");
		const head = Bun.spawnSync(["git", "rev-parse", "HEAD"], {
			stdout: "pipe",
		})
			.stdout.toString()
			.trim();
		const result = Bun.spawnSync(["bun", SCRIPT, "version", "canary", head], {
			stdout: "pipe",
			stderr: "pipe",
		});
		expect(result.exitCode).toBe(0);
		const commits = Bun.spawnSync(["git", "rev-list", "--count", head]);
		expect(commits.exitCode).toBe(0);
		expect(result.stdout.toString().trim()).toBe(
			`${JSON.parse(original).version}-canary.${commits.stdout.toString().trim()}.g${head.slice(0, 7)}`,
		);
		expect(readFileSync(manifest, "utf8")).toBe(original);
	});

	it("refuses an unknown channel with a usage error", () => {
		const result = Bun.spawnSync(["bun", SCRIPT, "version", "latest", SHA], {
			stdout: "pipe",
			stderr: "pipe",
		});
		expect(result.exitCode).toBe(2);
		expect(result.stderr.toString()).toContain("usage:");
	});
});
