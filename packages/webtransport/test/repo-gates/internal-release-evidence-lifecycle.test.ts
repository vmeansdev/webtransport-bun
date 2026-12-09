/** Release evidence lifecycle: bind, package, verify, promote. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
	attach,
	cleanupTemp,
	cli,
	editStatus,
	FAKE_TOKEN,
	type FakeRelease,
	type Fixture,
	fetchIwa,
	git,
	makeFixture,
	manifest,
	PROMOTE,
	passClaims,
	REPO,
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
			"evidence-iwa-direct-sockets-iwa-42-1.json",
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
			"evidence-iwa-direct-sockets-iwa-42-1.json",
			"evidence-native-local-gates-test-41-1.tar.gz",
		]);
		const locked = cli(fixture, "verify", "--require-ready");
		expect(locked.status, locked.stderr).toBe(0);
		// Rerunning a completed promotion re-verifies and changes nothing.
		const again = run(fixture, PROMOTE, "--root", fixture.root);
		expect(again.status, again.stderr).toBe(0);
		expect(again.stdout).toContain("already promoted");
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
		expect(manifest(readyOnly).promotion).not.toBeNull();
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

	it("always hashes downloaded assets, even when the API omits digests", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		const name = "evidence-iwa-direct-sockets-iwa-42-1.json";
		const path = join(releaseDir(fixture), name);
		const original = readFileSync(path, "utf8");
		// Same size, different bytes; the release API reports no digest.
		writeFileSync(path, original.replace("iwa-datagram", "iwa-datagrxm"));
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
		const calls = readState(fixture).calls.map((c) => `${c[0]} ${c[1]}`);
		expect(calls).not.toContain("release create");
		expect(calls).not.toContain("release upload");
	});

	it("verify fails closed on an evidence asset the manifest does not record", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(cli(fixture, "verify").status).toBe(0);
		attach(fixture, "evidence-unrecorded-dump-1.json", { env: "anything" });
		const verify = cli(fixture, "verify", "--integrity-only");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain(
			"release asset evidence-unrecorded-dump-1.json is not recorded in the manifest",
		);
		// A near-miss name is not a way around it.
		const other = makeFixture();
		readyCandidate(other);
		attach(other, "evidence-Dump.txt", "x");
		expect(cli(other, "verify", "--integrity-only").stderr).toContain(
			"has an evidence name but is neither",
		);
	});

	it("verify parses, binds and privacy-scans every fragment asset", () => {
		const fragment = (
			fixture: Fixture,
			extra: Record<string, unknown> = {},
		) => ({
			schemaVersion: 1,
			kind: "release-evidence-fragment",
			repository: REPO,
			commit: fixture.commit,
			tag: TAG,
			entries: [],
			...extra,
		});
		const verifyWith = (name: string, body: (f: Fixture) => unknown) => {
			const fixture = makeFixture();
			readyCandidate(fixture);
			attach(fixture, name, body(fixture));
			return cli(fixture, "verify", "--integrity-only");
		};
		const ok = verifyWith("release-evidence-fragment-release-1-1.json", (f) =>
			fragment(f),
		);
		expect(ok.status, ok.stderr).toBe(0);
		const credential = verifyWith(
			"release-evidence-fragment-release-2-1.json",
			(f) => ({ ...fragment(f), note: `token ${FAKE_TOKEN}` }),
		);
		expect(credential.status).toBe(1);
		expect(credential.stderr).toContain(
			"fragment release-evidence-fragment-release-2-1.json: privacy scan",
		);
		expect(credential.stderr).not.toContain(FAKE_TOKEN);
		const hostPath = verifyWith(
			"release-evidence-fragment-release-3-1.json",
			(f) => ({ ...fragment(f), tag: "cache:/opt/actions-runner/_work/x/y" }),
		);
		expect(hostPath.status).toBe(1);
		expect(hostPath.stderr).toContain("privacy scan");
		const unbound = verifyWith(
			"release-evidence-fragment-release-4-1.json",
			() => fragment({ commit: "e".repeat(40) } as Fixture),
		);
		expect(unbound.status).toBe(1);
		expect(unbound.stderr).toContain("not the candidate");
		const junk = verifyWith(
			"release-evidence-fragment-release-5-1.json",
			() => "{",
		);
		expect(junk.status).toBe(1);
		expect(junk.stderr).toContain("release-evidence-fragment-release-5-1.json");
		const extraEntry = verifyWith(
			"release-evidence-fragment-release-6-1.json",
			(f) => {
				const recorded = manifest(f).entries[0] as Record<string, unknown>;
				return fragment(f, {
					entries: [
						{
							...recorded,
							id: "native-local-gates-forged-1",
							asset: `evidence-native-local-gates-forged-1${String(recorded.asset).endsWith(".tar.gz") ? ".tar.gz" : ".json"}`,
						},
					],
				});
			},
		);
		expect(extraEntry.status).toBe(1);
		expect(extraEntry.stderr).toContain(
			"entry native-local-gates-forged-1 is not recorded in the manifest",
		);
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
		expect(cli(fixture, "verify").status).toBe(1);
		const integrity = cli(fixture, "verify", "--integrity-only");
		expect(integrity.status, integrity.stderr).toBe(0);
	});
});
