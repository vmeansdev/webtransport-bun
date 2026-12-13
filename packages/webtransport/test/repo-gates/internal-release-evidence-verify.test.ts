/** Release evidence lifecycle: verify against the pinned registry, the tag and the claims. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
	cleanupTemp,
	cli,
	editStatus,
	type FakeRelease,
	fetchIwa,
	git,
	makeFixture,
	PROMOTE,
	passClaims,
	readState,
	readyCandidate,
	releaseDir,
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
	it("always hashes downloaded assets, even when the API omits digests", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		const name = "evidence-iwa-direct-sockets-iwa-42-1.tar.gz";
		const path = join(releaseDir(fixture), name);
		const downloaded = readFileSync(path);
		// Same size, different bytes; the release API reports no digest.
		downloaded.writeUInt8(downloaded.readUInt8(0) ^ 1, 0);
		writeFileSync(path, downloaded);
		writeState(fixture, (state) => {
			(state.releases[TAG] as FakeRelease).omitDigests = true;
		});
		const verify = cli(fixture, "verify");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain(
			`asset ${name} sha256 does not match the manifest`,
		);
		const upload = cli(fixture, "upload", "--execute");
		expect(upload.status).toBe(1);
		expect(upload.stderr).toContain("assets are immutable");
		expect(readFileSync(path)).toEqual(downloaded);
	});

	it("never promotes from local assets or a stale candidate", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(
			run(
				fixture,
				PROMOTE,
				"--root",
				fixture.root,
				"--assets-dir",
				fixture.store,
			).status,
		).toBe(2);
		expect(
			run(fixture, PROMOTE, "--root", fixture.root, "--allow-stale-candidate")
				.status,
		).toBe(2);
		const audit = cli(
			fixture,
			"verify",
			"--assets-dir",
			join(fixture.root, ".release-evidence", "assets"),
		);
		expect(audit.status, audit.stderr).toBe(0);
		expect(audit.stdout).toContain("this is not release verification");
	});

	it("refuses a status file that downgrades a pinned gate", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		editStatus(fixture, (status) => {
			for (const claim of status.claims) {
				if (claim.id === "native-local-gates") {
					claim.gaRequired = false;
					claim.status = "pending";
					claim.evidenceIds = [];
				}
			}
		});
		const verify = cli(fixture, "verify");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain("differs from the pinned registry");
		expect(verify.stderr).toContain("claim native-local-gates status=pending");
		expect(
			run(fixture, PROMOTE, "--root", fixture.root, "--dry-run").status,
		).toBe(1);
	});

	it("judges the candidate by the registry it pinned, not a later edit", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		const registryPath = join(fixture.root, "docs", "release-claims.json");
		const relaxed = JSON.parse(readFileSync(registryPath, "utf8"));
		relaxed.claims[0].gaRequired = false;
		writeFileSync(registryPath, `${JSON.stringify(relaxed, null, "\t")}\n`);
		const verify = cli(fixture, "verify");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain("changed since the candidate");
		// Committing the edit makes HEAD differ beyond the evidence record.
		git(fixture.root, "add", "docs/release-claims.json");
		git(fixture.root, "commit", "-q", "-m", "relax a gate");
		const promote = run(fixture, PROMOTE, "--root", fixture.root, "--dry-run");
		expect(promote.status).toBe(1);
		expect(promote.stderr).toContain("beyond the evidence record");
	});

	it("upload resolves the tag and refuses another candidate's pre-release", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		expect(fetchIwa(fixture).status).toBe(0);
		writeState(fixture, (state) => {
			state.tags[TAG] = "9".repeat(40);
		});
		const moved = cli(fixture, "upload", "--create-prerelease", "--execute");
		expect(moved.status).toBe(1);
		expect(moved.stderr).toContain(`tag ${TAG} points to ${"9".repeat(40)}`);
		writeState(fixture, (state) => {
			state.tags["v1.0.0-rc.9"] = "8".repeat(40);
		});
		const other = cli(
			fixture,
			"upload",
			"--tag",
			"v1.0.0-rc.9",
			"--create-prerelease",
			"--execute",
		);
		expect(other.status).toBe(1);
		expect(other.stderr).toContain(
			`tag v1.0.0-rc.9 points to ${"8".repeat(40)}`,
		);
		const calls = readState(fixture).calls.map((c) => `${c[0]} ${c[1]}`);
		expect(calls).not.toContain("release create");
		expect(calls).not.toContain("release upload");
	});

	it("verify fails when the tag does not point at the candidate", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		writeState(fixture, (state) => {
			state.tags[TAG] = "f".repeat(40);
		});
		const verify = cli(fixture, "verify");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain(`tag ${TAG} points to ${"f".repeat(40)}`);
	});

	it("verify fails a GA claim whose evidence is for another claim", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		passClaims(fixture, {
			"native-local-gates": "iwa-direct-sockets-iwa-42-1",
		});
		const verify = cli(fixture, "verify");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain(
			"is not recorded as evidence for claim native-local-gates",
		);
	});

	it("integrity mode accepts a candidate that is still collecting evidence", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		editStatus(fixture, (status) => {
			for (const claim of status.claims) {
				if (claim.id === "iwa-direct-sockets") {
					claim.status = "pending";
					claim.evidenceIds = [];
				}
			}
		});
		const incomplete = cli(fixture, "verify");
		expect(incomplete.status).toBe(1);
		expect(incomplete.stderr).toContain(
			"claim iwa-direct-sockets status=pending",
		);
		const integrity = cli(fixture, "verify", "--integrity-only");
		expect(integrity.status, integrity.stderr).toBe(0);
	});
});
