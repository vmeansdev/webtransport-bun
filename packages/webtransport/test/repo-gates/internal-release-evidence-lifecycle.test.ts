/** Release evidence lifecycle: bind, package, verify, promote. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
	cleanupTemp,
	cli,
	editStatus,
	type FakeRelease,
	type Fixture,
	makeFixture,
	manifest,
	PROMOTE,
	readState,
	readyCandidate,
	run,
	TAG,
	writeState,
} from "../helpers/release-evidence-setup.ts";

// Lifecycle tests spawn the CLI, git and the fake gh many times; Windows
// runners need far more than the 5 s default.
setDefaultTimeout(60_000);

afterEach(cleanupTemp);

// ---- lifecycle -------------------------------------------------------------

describe("release evidence lifecycle", () => {
	it("binds the candidate, its pinned registry, and release-status together", () => {
		const fixture = makeFixture();
		const result = cli(
			fixture,
			"bind",
			"--commit",
			fixture.commit,
			"--tag",
			TAG,
		);
		expect(result.status, result.stderr).toBe(0);
		const bound = manifest(fixture);
		expect(bound.candidate).toEqual({ commit: fixture.commit, tag: TAG });
		expect(bound.packageVersion).toBe("1.0.0");
		expect(bound.claimRegistrySha256).toBe(
			createHash("sha256")
				.update(readFileSync(join(fixture.root, "docs", "release-claims.json")))
				.digest("hex"),
		);
		const status = JSON.parse(
			readFileSync(join(fixture.root, "docs", "release-status.json"), "utf8"),
		);
		expect(status.candidate.commit).toBe(fixture.commit);
		// The tag must name the committed base version...
		expect(
			cli(fixture, "bind", "--commit", fixture.commit, "--tag", "v1.0.1-rc.1")
				.status,
		).toBe(1);
		// ...and be the candidate pre-release, not the GA tag.
		expect(
			cli(fixture, "bind", "--commit", fixture.commit, "--tag", "v1.0.0")
				.status,
		).toBe(2);
	});

	it("packages, uploads, verifies and promotes, then locks the release", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(
			manifest(fixture)
				.entries.map((e) => e.asset)
				.sort(),
		).toEqual([
			"evidence-iwa-direct-sockets-iwa-42-1.tar.gz",
			"evidence-native-local-gates-test-41-1.tar.gz",
		]);
		expect(readState(fixture).releases[TAG]?.isPrerelease).toBe(true);
		const verify = cli(fixture, "verify");
		expect(verify.status, verify.stderr).toBe(0);
		expect(verify.stdout).toContain("verify passed: 2 asset(s)");

		const promote = run(fixture, PROMOTE, "--root", fixture.root);
		expect(promote.status, promote.stderr).toBe(0);
		const status = JSON.parse(
			readFileSync(join(fixture.root, "docs", "release-status.json"), "utf8"),
		);
		expect(status.candidate).toEqual({
			commit: fixture.commit,
			readiness: "ready",
		});
		expect(manifest(fixture).promotion?.assets.map((a) => a.name)).toEqual([
			"evidence-iwa-direct-sockets-iwa-42-1.tar.gz",
			"evidence-native-local-gates-test-41-1.tar.gz",
		]);
		const locked = cli(fixture, "verify", "--require-ready");
		expect(locked.status, locked.stderr).toBe(0);
		// Rerunning a completed promotion re-verifies and changes nothing.
		const records = () =>
			["release-status.json", "release-evidence-manifest.json"].map((file) =>
				readFileSync(join(fixture.root, "docs", file), "utf8"),
			);
		const original = records();
		const again = run(fixture, PROMOTE, "--root", fixture.root);
		expect(again.status, again.stderr).toBe(0);
		expect(again.stdout).toContain("already promoted");
		expect(records()).toEqual(original);
	});

	const statusPath = (fixture: Fixture) =>
		join(fixture.root, "docs", "release-status.json");

	it("completes a promotion interrupted after the lock was written", () => {
		const lockedOnly = makeFixture();
		readyCandidate(lockedOnly);
		expect(run(lockedOnly, PROMOTE, "--root", lockedOnly.root).status).toBe(0);
		editStatus(lockedOnly, (status) => {
			status.candidate.readiness = "pending";
		});
		const resumed = run(lockedOnly, PROMOTE, "--root", lockedOnly.root);
		expect(resumed.status, resumed.stderr).toBe(0);
		expect(
			JSON.parse(readFileSync(statusPath(lockedOnly), "utf8")).candidate
				.readiness,
		).toBe("ready");
		expect(cli(lockedOnly, "verify", "--require-ready").status).toBe(0);
	}, 60_000);

	it("completes a promotion whose status landed before the lock", () => {
		const readyOnly = makeFixture();
		readyCandidate(readyOnly);
		editStatus(readyOnly, (status) => {
			status.candidate.commit = readyOnly.commit;
			status.candidate.readiness = "ready";
		});
		const completed = run(readyOnly, PROMOTE, "--root", readyOnly.root);
		expect(completed.status, completed.stderr).toBe(0);
		expect(manifest(readyOnly).promotion?.assets).toHaveLength(2);
		expect(cli(readyOnly, "verify", "--require-ready").status).toBe(0);
	}, 60_000);

	it("does not resume a promotion whose release changed in between", () => {
		const tampered = makeFixture();
		readyCandidate(tampered);
		expect(run(tampered, PROMOTE, "--root", tampered.root).status).toBe(0);
		editStatus(tampered, (status) => {
			status.candidate.readiness = "pending";
		});
		writeState(tampered, (state) => {
			state.tags[TAG] = "c".repeat(40);
		});
		expect(run(tampered, PROMOTE, "--root", tampered.root).status).toBe(1);
	}, 60_000);

	it("detects an evidence asset added after promotion", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(run(fixture, PROMOTE, "--root", fixture.root).status).toBe(0);
		writeState(fixture, (state) => {
			const release = state.releases[TAG] as FakeRelease;
			writeFileSync(join(release.dir, "evidence-late-addition.json"), "{}\n");
			release.assets.push({
				name: "evidence-late-addition.json",
				size: 3,
				digest: `sha256:${createHash("sha256").update("{}\n").digest("hex")}`,
			});
		});
		const added = cli(fixture, "verify", "--require-ready");
		expect(added.status).toBe(1);
		expect(added.stderr).toContain("changed since promotion");
	});

	it("detects the candidate tag moving after promotion", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(run(fixture, PROMOTE, "--root", fixture.root).status).toBe(0);
		writeState(fixture, (state) => {
			state.tags[TAG] = "e".repeat(40);
		});
		const moved = cli(fixture, "verify", "--require-ready");
		expect(moved.status).toBe(1);
		expect(moved.stderr).toContain("moved since promotion");
	});

	it("gates GA on a tag that points at the candidate commit", () => {
		const fixture = makeFixture("1.0.0");
		readyCandidate(fixture);
		expect(run(fixture, PROMOTE, "--root", fixture.root).status).toBe(0);
		writeState(fixture, (state) => {
			state.tags["v1.0.0"] = fixture.commit;
		});
		const ga = cli(fixture, "verify", "--ga-tag", "v1.0.0", "--require-ready");
		expect(ga.status, ga.stderr).toBe(0);
		writeState(fixture, (state) => {
			state.tags["v1.0.0"] = "d".repeat(40);
		});
		const elsewhere = cli(
			fixture,
			"verify",
			"--ga-tag",
			"v1.0.0",
			"--require-ready",
		);
		expect(elsewhere.status).toBe(1);
		expect(elsewhere.stderr).toContain("GA tag v1.0.0 points to");
	});
});
