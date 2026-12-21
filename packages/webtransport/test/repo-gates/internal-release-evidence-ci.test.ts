/** Release evidence lifecycle: upload gating, CI fragments and registered producers. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
	producerPolicyProblems,
	type RegisteredClaim,
	validateRegistry,
} from "../../../../scripts/release-claims.ts";
import { runSourceProblem } from "../../../../scripts/release-evidence-lib.ts";

import {
	CLI,
	cleanupTemp,
	cli,
	commandRecord,
	FAKE_TOKEN,
	FIXTURE_RUNS,
	FIXTURE_WORKFLOWS,
	fuzzSmoke,
	git,
	inputDir,
	iwaEvidencePair,
	makeFixture,
	manifest,
	nativeGates,
	PROJECT_ROOT,
	packageLocal,
	producer,
	REPO,
	readState,
	registered,
	runView,
	TAG,
	temp,
	writeState,
	writeTree,
} from "../helpers/release-evidence-setup.ts";

// Lifecycle tests spawn the CLI, git and the fake gh many times; Windows
// runners need far more than the 5 s default.
setDefaultTimeout(60_000);

afterEach(cleanupTemp);

function fetchIwa(fixture: ReturnType<typeof makeFixture>) {
	const name = `iwa-proof-${fixture.commit}`;
	const artifact = temp("wt-iwa-dispatch-");
	writeTree(
		join(artifact, ".release-evidence", "iwa"),
		iwaEvidencePair(fixture.commit),
	);
	writeState(fixture, (state) => {
		state.runs["42"] = {
			...runView(
				fixture,
				42,
				{ workflowName: "IWA", event: "workflow_dispatch" },
				artifact,
				name,
			),
			workflowName: "IWA Interop",
		};
	});
	return cli(
		fixture,
		"fetch",
		"--run",
		"42",
		"--artifact",
		name,
		"--select",
		".release-evidence/iwa/evidence.json",
		"--select",
		".release-evidence/iwa/evidence-chrome-beta.json",
		"--redact-host-paths",
		"--claim",
		"iwa-direct-sockets",
	);
}

describe("release evidence lifecycle", () => {
	it("binds registered push, dispatch and scheduled runs to their candidate checkout", () => {
		const commit = "a".repeat(40);
		for (const event of ["push", "workflow_dispatch", "schedule"]) {
			expect(
				runSourceProblem({ event, headSha: commit }, commit),
			).toBeUndefined();
			expect(
				runSourceProblem({ event, headSha: "b".repeat(40) }, commit),
			).toContain("not the candidate");
		}
		// The separate workflow_run publisher consumes a release run's artifacts.
		// The registered producer for the package proof is that original release run.
		for (const event of [
			"pull_request",
			"pull_request_target",
			"workflow_run",
			undefined,
		]) {
			expect(runSourceProblem({ event, headSha: commit }, commit)).toContain(
				"exact candidate checkout",
			);
		}
	});

	it("upload is a dry run by default and never creates a release unasked", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		expect(fetchIwa(fixture).status).toBe(0);
		const missing = cli(fixture, "upload", "--execute");
		expect(missing.status).toBe(1);
		expect(missing.stderr).toContain("--create-prerelease");
		const dry = cli(fixture, "upload", "--create-prerelease");
		expect(dry.status, dry.stderr).toBe(0);
		expect(dry.stdout).toContain("dry run");
		const calls = readState(fixture).calls.map((c) => `${c[0]} ${c[1]}`);
		expect(calls).not.toContain("release create");
		expect(calls).not.toContain("release upload");
	});

	it("refuses evidence that fails the privacy scan and records nothing", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const encoded = Buffer.from(`LOKALISE_API_TOKEN=${FAKE_TOKEN}`).toString(
			"base64",
		);
		const dir = writeTree(inputDir(fixture, "leak"), {
			...nativeGates(fixture.commit),
			"build.log": `starting\n${encoded}\n`,
		});
		const result = packageLocal(
			fixture,
			"native-local-gates",
			"native-local-gates-test-41-1",
			dir,
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("privacy scan");
		expect(result.stderr).not.toContain(FAKE_TOKEN);
		expect(result.stdout).not.toContain(FAKE_TOKEN);
		expect(result.stdout, "encoded token stdout leak").not.toContain(encoded);
		expect(result.stderr, "encoded token stderr leak").not.toContain(encoded);
		expect(manifest(fixture).entries).toEqual([]);
		expect(existsSync(join(fixture.root, ".release-evidence", "assets"))).toBe(
			false,
		);
	});

	it("isolates native proof failures under a registered Actions producer", () => {
		const fixture = makeFixture();
		const bound = cli(
			fixture,
			"bind",
			"--commit",
			fixture.commit,
			"--tag",
			TAG,
		);
		expect(bound.status, bound.stderr).toBe(0);
		const name = "release-evidence-native-gates-ubuntu-24.04";
		const fetchProof = (id: number, files: Record<string, unknown>) => {
			const artifact = writeTree(temp("wt-native-proof-"), files);
			writeState(fixture, (state) => {
				state.runs[String(id)] = runView(
					fixture,
					id,
					{
						workflowName: "test",
						jobs: [
							{
								name: "test (ubuntu-24.04, 1.5.0)",
								status: "completed",
								conclusion: "success",
							},
						],
					},
					artifact,
					name,
				);
			});
			return cli(
				fixture,
				"fetch",
				"--run",
				String(id),
				"--artifact",
				name,
				"--claim",
				"native-local-gates",
			);
		};
		const valid = nativeGates(fixture.commit);
		const lane = "commands/bun-test-Linux.json";
		const encoded = Buffer.from(FAKE_TOKEN).toString("base64url");
		const leak = fetchProof(81, {
			...valid,
			[lane]: { ...valid[lane], toolchain: { name: "bun", version: encoded } },
		});
		expect(leak.status).toBe(1);
		expect(leak.stderr, "encoded command credential scan bypass").toContain(
			"privacy scan",
		);
		for (const output of [leak.stdout, leak.stderr]) {
			expect(output).not.toContain(encoded);
			expect(output).not.toContain(FAKE_TOKEN);
		}
		const missing = fetchProof(82, { ...valid, [lane]: {} });
		expect(missing.status).toBe(1);
		expect(missing.stderr, "empty Linux lane schema bypass").toContain(
			"native-local-gates content",
		);
		expect(missing.stderr).toContain(lane);
		const failed = fetchProof(83, {
			...valid,
			[lane]: { ...valid[lane], exitCode: 3 },
		});
		expect(failed.status).toBe(1);
		expect(
			failed.stderr,
			"positive nonzero command exit not reported",
		).toContain(`${lane}: artifact records exitCode 3`);
		expect(failed.stderr, "command proof accepts exit 3").toContain(
			`${lane}: exitCode 3`,
		);
		expect(manifest(fixture).entries).toEqual([]);
		const accepted = fetchProof(84, valid);
		expect(accepted.status, accepted.stderr).toBe(0);
		expect(manifest(fixture).entries.map((e) => e.producer.runId)).toEqual([
			84,
		]);
	});

	it("refuses passed evidence without positive proof, or with a failure", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const empty = writeTree(inputDir(fixture, "empty"), { "x.json": {} });
		const refusedEmpty = packageLocal(
			fixture,
			"native-local-gates",
			"native-local-gates-test-41-1",
			empty,
		);
		expect(refusedEmpty.status).toBe(1);
		expect(refusedEmpty.stderr).toContain("native-local-gates content");
		const gates = nativeGates(fixture.commit);
		gates["commands/bun-test-Linux.json"].exitCode = 3;
		const failed = writeTree(inputDir(fixture, "failed"), gates);
		const refusedFailed = packageLocal(
			fixture,
			"native-local-gates",
			"native-local-gates-local-2",
			failed,
		);
		expect(refusedFailed.status).toBe(1);
		expect(refusedFailed.stderr).toContain("exitCode 3");
		const unknown = writeTree(
			inputDir(fixture, "unknown"),
			nativeGates(fixture.commit),
		);
		const refusedUnknown = packageLocal(
			fixture,
			"made-up-claim",
			"made-up-claim-local-1",
			unknown,
		);
		expect(refusedUnknown.status).toBe(1);
		expect(refusedUnknown.stderr).toContain("not in docs/release-claims.json");
		expect(manifest(fixture).entries).toEqual([]);
	});

	it("fetches a CI run artifact only when the run built the candidate and succeeded", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const artifact = writeTree(temp("wt-evidence-artifact-"), {
			"release-smoke.json": fuzzSmoke(),
		});
		writeState(fixture, (state) => {
			state.runs["11"] = runView(fixture, 11, {}, artifact);
			state.runs["12"] = runView(
				fixture,
				12,
				{ headSha: "b".repeat(40) },
				artifact,
			);
			state.runs["13"] = runView(
				fixture,
				13,
				{ conclusion: "failure" },
				artifact,
			);
			state.runs["14"] = runView(
				fixture,
				14,
				{ event: "pull_request" },
				artifact,
			);
		});
		const fetch = (id: string) =>
			cli(
				fixture,
				"fetch",
				"--run",
				id,
				"--artifact",
				"fuzz-evidence",
				"--claim",
				"fuzz-gates",
			);
		const wrongCommit = fetch("12");
		expect(wrongCommit.status).toBe(1);
		expect(wrongCommit.stderr).toContain("not the candidate");
		const failedRun = fetch("13");
		expect(failedRun.status).toBe(1);
		expect(failedRun.stderr).toContain("concluded failure");
		const merged = fetch("14");
		expect(merged.status).toBe(1);
		expect(merged.stderr).toContain(
			"event pull_request does not establish an exact candidate checkout",
		);
		const ok = fetch("11");
		expect(ok.status, ok.stderr).toBe(0);
		const entry = manifest(fixture).entries[0];
		expect(entry?.id).toBe("fuzz-gates-fuzz-evidence-11-1");
		expect(entry?.producer).toMatchObject({
			kind: "github-actions",
			repository: REPO,
			workflow: "fuzz",
			runId: 11,
			runAttempt: 1,
			url: `https://github.com/${REPO}/actions/runs/11`,
			headSha: fixture.commit,
			artifact: { id: 1101, name: "fuzz-evidence" },
		});
	});

	it("takes CI evidence only from the run's own artifact", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const forged = writeTree(inputDir(fixture, "forged"), {
			"release-smoke.json": fuzzSmoke(),
		});
		const artifact = writeTree(temp("wt-evidence-artifact-"), {
			"release-smoke.json": fuzzSmoke(),
		});
		writeState(fixture, (state) => {
			state.runs["21"] = runView(
				fixture,
				21,
				{ workflowName: "release", status: "in_progress", conclusion: "" },
				artifact,
			);
			state.runs["22"] = runView(fixture, 22, {}, artifact);
			state.runs["23"] = runView(
				fixture,
				23,
				{
					artifactListing: [
						{
							id: 2301,
							name: "fuzz-evidence",
							digest: `sha256:${"f".repeat(64)}`,
							expired: false,
						},
					],
				},
				artifact,
			);
			state.runs["29"] = runView(
				fixture,
				29,
				{ artifactListing: [] },
				artifact,
			);
			const active = {
				workflowName: "release",
				status: "in_progress",
				conclusion: "",
			};
			state.runs["24"] = runView(
				fixture,
				24,
				{ ...active, workflowName: "fuzz" },
				artifact,
			);
			state.runs["25"] = runView(
				fixture,
				25,
				{ ...active, status: "queued" },
				artifact,
			);
			state.runs["26"] = runView(
				fixture,
				26,
				{ ...active, ...FIXTURE_RUNS.fuzz },
				artifact,
			);
			state.runs["27"] = runView(
				fixture,
				27,
				{ ...active, workflowName: "fuzz", ...FIXTURE_RUNS.release },
				artifact,
			);
			state.runs["28"] = runView(
				fixture,
				28,
				{
					...active,
					jobs: [
						...(FIXTURE_RUNS.release?.jobs ?? []),
						{ name: "other", status: "completed", conclusion: "failure" },
					],
				},
				artifact,
			);
		});
		// Local bytes can never be stamped with a run's provenance.
		const package_ = cli(
			fixture,
			"package",
			"--claim",
			"fuzz-gates",
			"--input",
			forged,
			"--run-id",
			"23",
			"--workflow",
			"fuzz",
		);
		expect(package_.status).toBe(2);
		expect(package_.stderr).toContain("fetch --run");
		const fetch = (
			runId: string,
			{
				workflow,
				artifactName = "fuzz-evidence",
			}: { workflow?: string; artifactName?: string } = {},
			env: Record<string, string> = {},
		) =>
			spawnSync(
				process.execPath,
				[
					CLI,
					"fetch",
					"--run",
					runId,
					"--artifact",
					artifactName,
					"--claim",
					"fuzz-gates",
					...(workflow ? ["--workflow", workflow] : []),
					"--root",
					fixture.root,
				],
				{
					cwd: fixture.root,
					env: { ...fixture.env, ...env },
					encoding: "utf8",
				},
			);
		const unfinished = fetch("21");
		expect(unfinished.status).toBe(1);
		expect(unfinished.stderr).toContain("only a completed run");
		const wrongWorkflow = fetch("22", { workflow: "release" });
		expect(wrongWorkflow.status).toBe(1);
		expect(wrongWorkflow.stderr).toContain("is workflow fuzz");
		const unlisted = fetch("29");
		expect(unlisted.status).toBe(1);
		expect(
			unlisted.stderr,
			"registered missing listing misdiagnosis",
		).toContain("lists 0 artifact(s) named fuzz-evidence");
		const missing = fetch("22", { artifactName: "missing-artifact" });
		expect(missing.status).toBe(1);
		expect(missing.stderr).toContain(
			"lists 0 artifact(s) named missing-artifact",
		);
		// A matching runner alone cannot turn arbitrary unfinished work into evidence.
		const context = (id: string) => ({
			GITHUB_RUN_ID: id,
			GITHUB_SHA: fixture.commit,
			GITHUB_REPOSITORY: REPO,
		});
		for (const id of ["24", "25", "26", "27"]) {
			const refused = fetch(id, {}, context(id));
			expect(refused.status, `run ${id}: ${refused.stderr}`).toBe(1);
			expect(refused.stderr).toContain("only a completed run");
		}
		for (const wrong of [
			{ GITHUB_RUN_ID: "22" },
			{ GITHUB_SHA: "a".repeat(40) },
			{ GITHUB_REPOSITORY: "other/repo" },
		]) {
			const refused = fetch("21", {}, { ...context("21"), ...wrong });
			expect(refused.status, refused.stderr).toBe(1);
			expect(refused.stderr).toContain("only a completed run");
		}
		const failedSelf = fetch("28", {}, context("28"));
		expect(failedSelf.status).toBe(1);
		expect(failedSelf.stderr).toContain("unsuccessful job");
		expect(manifest(fixture).entries).toEqual([]);
		const self = fetch("21", {}, context("21"));
		expect(self.status, self.stderr).toBe(0);
		const done = fetch("23");
		expect(done.status, done.stderr).toBe(0);
		const entry = manifest(fixture).entries.find(
			(e) => e.id === "fuzz-gates-fuzz-evidence-23-1",
		);
		const recorded = entry?.producer.artifact as {
			id: number;
			name: string;
			digest: string;
		};
		expect(recorded.name).toBe("fuzz-evidence");
		expect(recorded.id).toBe(2301);
		const digest = createHash("sha256")
			.update("release-smoke.json")
			.update(readFileSync(join(artifact, "release-smoke.json")))
			.digest("hex");
		// The API digest identifies the uploaded archive, not the extracted files.
		expect(recorded.digest).not.toBe(`sha256:${digest}`);
		expect(recorded.digest, "opaque Actions archive digest substitution").toBe(
			`sha256:${"f".repeat(64)}`,
		);
		// Verify re-checks the artifact against the run's listing.
		expect(
			cli(fixture, "upload", "--create-prerelease", "--execute").status,
		).toBe(0);
		writeState(fixture, (state) => {
			(state.runs["21"] as Record<string, unknown>).status = "completed";
			(state.runs["21"] as Record<string, unknown>).conclusion = "success";
		});
		const intact = cli(fixture, "verify", "--integrity-only");
		expect(intact.status, intact.stderr).toBe(0);
		writeState(fixture, (state) => {
			(state.runs["23"] as Record<string, unknown>).artifactListing = [
				{
					id: 2301,
					name: "fuzz-evidence",
					digest: `sha256:${"0".repeat(64)}`,
					expired: false,
				},
			];
		});
		const swapped = cli(fixture, "verify", "--integrity-only");
		expect(swapped.status).toBe(1);
		expect(swapped.stderr).toContain("with the recorded digest");
	});

	it("accepts CI evidence only from the claim's registered workflow, job and artifact", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const smoke = { "release-smoke.json": fuzzSmoke() };
		const artifact = writeTree(temp("wt-evidence-artifact-"), smoke);
		writeState(fixture, (state) => {
			// Any successful workflow at the candidate SHA can upload
			// schema-valid bytes; only the registered producer is evidence.
			state.runs["51"] = runView(
				fixture,
				51,
				{ workflowName: "scratch", jobs: FIXTURE_RUNS.fuzz?.jobs },
				artifact,
			);
			// The registered workflow, but the producing job never ran.
			state.runs["52"] = runView(fixture, 52, { jobs: [] }, artifact);
			// The registered workflow whose producing job failed.
			state.runs["53"] = runView(
				fixture,
				53,
				{
					jobs: [{ name: "fuzz", status: "completed", conclusion: "failure" }],
				},
				artifact,
			);
			// The registered workflow, an unregistered artifact.
			state.runs["54"] = runView(
				fixture,
				54,
				{},
				artifact,
				"fuzz-evidence-extra",
			);
			state.runs["55"] = runView(fixture, 55, {}, artifact);
		});
		const fetch = (runId: string, name = "fuzz-evidence") =>
			cli(
				fixture,
				"fetch",
				"--run",
				runId,
				"--artifact",
				name,
				"--claim",
				"fuzz-gates",
			);
		const scratch = fetch("51");
		expect(scratch.status, "unregistered workflow with matching job").toBe(1);
		expect(scratch.stderr).toContain("is not a registered producer");
		expect(scratch.stderr).toContain(
			"run workflow is .github/workflows/scratch.yml, not .github/workflows/fuzz.yml",
		);
		const missingJob = fetch("52");
		expect(missingJob.status).toBe(1);
		expect(missingJob.stderr).toContain("no fuzz job ran in the run");
		const failedJob = fetch("53");
		expect(failedJob.status).toBe(1);
		expect(failedJob.stderr).toContain(
			"a fuzz job did not complete successfully",
		);
		const extraArtifact = fetch("54", "fuzz-evidence-extra");
		expect(extraArtifact.status).toBe(1);
		expect(extraArtifact.stderr).toContain(
			"artifact fuzz-evidence-extra does not match fuzz-evidence",
		);
		expect(manifest(fixture).entries).toEqual([]);
		const ok = fetch("55");
		expect(ok.status, ok.stderr).toBe(0);
		expect(manifest(fixture).entries[0]?.producer).toMatchObject({
			workflow: "fuzz",
			workflowPath: ".github/workflows/fuzz.yml",
		});
		// verify re-reads the run's workflow file and re-applies the policy.
		expect(
			cli(fixture, "upload", "--create-prerelease", "--execute").status,
		).toBe(0);
		expect(cli(fixture, "verify", "--integrity-only").status).toBe(0);
		writeState(fixture, (state) => {
			Object.assign(state.runs["55"] as Record<string, unknown>, {
				path: ".github/workflows/scratch.yml",
				event: "pull_request",
			});
		});
		const moved = cli(fixture, "verify", "--integrity-only");
		expect(moved.status).toBe(1);
		expect(moved.stderr).toContain(
			"ran .github/workflows/scratch.yml, not .github/workflows/fuzz.yml",
		);
		expect(moved.stderr).toContain("does not accept this producer");
		expect(moved.stderr).toContain(
			"event pull_request does not establish an exact candidate checkout",
		);
		writeState(fixture, (state) => {
			Object.assign(state.runs["55"] as Record<string, unknown>, {
				event: "push",
			});
		});
		const changedPath = cli(fixture, "verify", "--integrity-only");
		expect(changedPath.status).toBe(1);
		expect(
			changedPath.stderr,
			"workflow drift masked without event drift",
		).toContain(
			"ran .github/workflows/scratch.yml, not .github/workflows/fuzz.yml",
		);
		expect(changedPath.stderr).toContain("does not accept this producer");
		writeState(fixture, (state) => {
			Object.assign(state.runs["55"] as Record<string, unknown>, {
				path: ".github/workflows/fuzz.yml",
				event: "pull_request",
			});
		});
		const changedEvent = cli(fixture, "verify", "--integrity-only");
		expect(changedEvent.status, "event-only drift ignored").toBe(1);
		expect(changedEvent.stderr).toContain(
			"event pull_request does not establish an exact candidate checkout",
		);
	});

	it("refuses a producer whose workflow at the candidate is not the reviewed one", () => {
		const claim = registered("fuzz-gates");
		const run = {
			path: ".github/workflows/fuzz.yml@refs/heads/main",
			artifact: "fuzz-evidence",
			jobs: [{ name: "fuzz", status: "completed", conclusion: "success" }],
		};
		const reviewed = (path: string) => FIXTURE_WORKFLOWS[path];
		expect(producerPolicyProblems(claim, run, reviewed)).toEqual([]);
		const edited = (path: string) =>
			`${FIXTURE_WORKFLOWS[path] ?? ""}      - run: echo forged\n`;
		expect(producerPolicyProblems(claim, run, edited).join("\n")).toContain(
			"is not the reviewed workflow",
		);
		expect(
			producerPolicyProblems(claim, run, () => undefined).join("\n"),
		).toContain("does not exist at the candidate");
		// Matrix and templated job names are matched by their workflow name.
		const matrix = registered("native-local-gates");
		expect(
			producerPolicyProblems(
				matrix,
				{
					path: ".github/workflows/test.yml",
					artifact: "release-evidence-native-gates-macos-latest",
					jobs: [
						{
							name: "test (macos-latest, 1.3.14)",
							status: "completed",
							conclusion: "success",
						},
					],
				},
				reviewed,
			),
		).toEqual([]);
	});

	it("enforces the committed native artifact policy across matrix legs", () => {
		const source = (path: string) =>
			readFileSync(join(PROJECT_ROOT, path), "utf8").replaceAll("\r\n", "\n");
		const { claims } = JSON.parse(source("docs/release-claims.json")) as {
			claims: RegisteredClaim[];
		};
		const claim = claims.find((c) => c.id === "native-local-gates");
		if (!claim) throw new Error("Missing native-local-gates claim");
		const check = (os: string) =>
			producerPolicyProblems(
				claim,
				{
					path: ".github/workflows/test.yml",
					artifact: `release-evidence-native-gates-${os}`,
					jobs: ["ubuntu-24.04", "macos-latest", "windows-latest"].map(
						(platform) => ({
							name: `test (${platform}, 1.5.0)`,
							status: "completed",
							conclusion: "success",
						}),
					),
				},
				source,
			);
		expect(check("ubuntu-24.04")).toEqual([]);
		for (const os of ["macos-latest", "windows-latest"]) {
			expect(
				check(os).join("\n"),
				"platform-specific native artifact restriction",
			).toContain(
				`artifact release-evidence-native-gates-${os} does not match release-evidence-native-gates-ubuntu-24.04`,
			);
		}
	});

	it("registry: machine claims name producers, human records have none", () => {
		const claims = (claim: Record<string, unknown>) => ({
			schemaVersion: 1,
			claims: [{ id: "x", surface: "release", gaRequired: true, ...claim }],
		});
		const commandProof = {
			kind: "command-records",
			files: [{ match: "commands/*.json", schema: "command-record" }],
		};
		expect(
			validateRegistry(claims({ proof: commandProof })).join("\n"),
		).toContain("must name its CI producer");
		expect(
			validateRegistry(
				claims({
					proof: commandProof,
					producers: [
						{ workflow: "test", workflowSha256: "x", jobs: [], artifact: "a" },
					],
				}),
			).join("\n"),
		).toContain(".workflow: must be a .github/workflows/<file> path");
		expect(
			validateRegistry(
				claims({
					proof: {
						kind: "review-record",
						files: [{ match: "review.json", schema: "review-record" }],
					},
					producers: [producer("test.yml", ["test"], "x")],
				}),
			).join("\n"),
		).toContain("is human work and has no CI producer");
		const committed = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "docs", "release-claims.json"), "utf8"),
		) as { claims: RegisteredClaim[] };
		expect(validateRegistry(committed)).toEqual([]);
		expect(
			committed.claims
				.filter((claim) => !claim.producers)
				.map((claim) => claim.id)
				.sort(),
		).toEqual(["auto-review-zero-p0-p4", "final-no-change-confirmation"]);
		expect(
			committed.claims.find((claim) => claim.id === "iwa-direct-sockets")
				?.producers,
		).toMatchObject([
			{
				workflow: ".github/workflows/iwa.yml",
				jobs: ["iwa-interop"],
				artifact: "iwa-proof-*",
			},
		]);
	});

	it("never packages IWA evidence locally", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const local = packageLocal(
			fixture,
			"iwa-direct-sockets",
			"iwa-direct-sockets-local-1",
			writeTree(inputDir(fixture, "iwa"), iwaEvidencePair(fixture.commit)),
		);
		expect(local.status).toBe(1);
		expect(local.stderr).toContain("GitHub Actions run");
		expect(manifest(fixture).entries).toEqual([]);
		const fetched = fetchIwa(fixture);
		expect(fetched.status, "valid IWA dispatch denied").toBe(0);
		expect(manifest(fixture).entries[0]?.producer).toMatchObject({
			kind: "github-actions",
			workflow: "IWA Interop",
			workflowPath: ".github/workflows/iwa.yml",
			artifact: { name: `iwa-proof-${fixture.commit}` },
		});
	});
});

it("R5E10 fetch checks original publish bytes and accepts a separate candidate audit run", () => {
	const fixture = makeFixture();
	const source = (path: string) =>
		readFileSync(join(PROJECT_ROOT, path), "utf8").replaceAll("\r\n", "\n");
	const { claims } = JSON.parse(source("docs/release-claims.json")) as {
		claims: RegisteredClaim[];
	};
	const selected = claims.filter((claim) =>
		["package-artifact", "supply-chain-provenance"].includes(claim.id),
	);
	writeTree(fixture.root, {
		"docs/release-claims.json": { schemaVersion: 1, claims: selected },
		"docs/release-status.json": {
			schemaVersion: 2,
			candidate: { commit: null, readiness: "pending" },
			claims: selected.map(({ id, surface, gaRequired }) => ({
				id,
				surface,
				gaRequired,
				status: "pending",
				evidenceIds: [],
			})),
		},
		".github/workflows/release.yml": source(".github/workflows/release.yml"),
		".github/workflows/supply-chain.yml": source(
			".github/workflows/supply-chain.yml",
		),
	});
	git(fixture.root, "add", ".");
	git(fixture.root, "commit", "-qm", "Pin release and audit producer fixtures");
	fixture.commit = git(fixture.root, "rev-parse", "HEAD");
	const commit = fixture.commit;
	const version = TAG.slice(1);
	const name = `webtransport-bun-webtransport-${version}.tgz`;
	const bytes = `${"x".repeat(64 * 1024)}trailing bytes`;
	const release = writeTree(inputDir(fixture, "release"), {
		[name]: `${bytes}changed`,
		"candidate-identity.json": {
			schemaVersion: 1,
			repository: REPO,
			workflowPath: ".github/workflows/release.yml",
			releaseRunId: 58,
			releaseRunAttempt: 2,
			candidateCommit: commit,
			tag: TAG,
			packageVersion: version,
			tarball: name,
			tarballSha256: createHash("sha256").update(bytes).digest("hex"),
		},
	});
	const install = (value: string) =>
		commandRecord(commit, "npm-install-published", [
			"npm",
			"install",
			"--ignore-scripts",
			"--save-exact",
			`@webtransport-bun/webtransport@${value}`,
		]);
	const audit = writeTree(inputDir(fixture, "audit"), {
		"commands/npm-install-published.json": install("1.0.0-rc.3"),
		"commands/npm-audit-signatures.json": commandRecord(
			commit,
			"npm-audit-signatures",
			["npm", "audit", "signatures"],
		),
	});
	const job = (name: string) => [
		{ name, status: "completed", conclusion: "success" },
	];
	writeState(fixture, (state) => {
		state.tags[TAG] = commit;
		state.runs["58"] = runView(
			fixture,
			58,
			{ workflowName: "release", attempt: 2, jobs: job("release") },
			release,
			"npm-publish-input-2",
		);
		state.runs["59"] = {
			...runView(
				fixture,
				59,
				{
					event: "workflow_dispatch",
					path: ".github/workflows/supply-chain.yml",
					jobs: job("Record npm audit signatures for the published version"),
				},
				audit,
				"release-evidence-supply-chain",
			),
			workflowName: "supply-chain",
		};
	});
	const bound = cli(fixture, "bind", "--commit", commit, "--tag", TAG);
	expect(bound.status, bound.stderr).toBe(0);
	const fetchRelease = () =>
		cli(
			fixture,
			"fetch",
			"--run",
			"58",
			"--artifact",
			"npm-publish-input-2",
			"--claim",
			"package-artifact",
			"--select",
			"candidate-identity.json",
		);
	const fetchAudit = () =>
		cli(
			fixture,
			"fetch",
			"--run",
			"59",
			"--artifact",
			"release-evidence-supply-chain",
			"--claim",
			"supply-chain-provenance",
		);
	const damaged = fetchRelease();
	expect(
		damaged.stderr,
		"selecting identity cannot hide tarball damage",
	).toContain("tarball digest mismatch");
	expect(damaged.status).toBe(1);
	const stale = fetchAudit();
	expect(stale.stderr).toContain(
		"missing exact command lane npm-install-published",
	);
	expect(stale.status).toBe(1);
	expect(manifest(fixture).entries).toEqual([]);
	writeTree(release, { [name]: bytes });
	writeTree(audit, { "commands/npm-install-published.json": install(version) });
	const published = fetchRelease();
	expect(published.status, published.stderr).toBe(0);
	const audited = fetchAudit();
	expect(audited.status, audited.stderr).toBe(0);
	expect(
		manifest(fixture).entries.map((entry) => entry.producer.runId),
	).toEqual([58, 59]);
	const uploaded = cli(fixture, "upload", "--create-prerelease", "--execute");
	expect(uploaded.status, uploaded.stderr).toBe(0);
	const verified = cli(fixture, "verify", "--integrity-only");
	expect(verified.status, verified.stderr).toBe(0);
});

it("R5E13 recorder forwards the selected package runtime version to the real child", () => {
	const fixture = makeFixture();
	for (const script of ["record-command.ts", "record-identity.ts"]) {
		writeTree(fixture.root, {
			[`scripts/${script}`]: readFileSync(
				join(PROJECT_ROOT, "scripts", script),
				"utf8",
			),
		});
	}
	const result = spawnSync(
		process.execPath,
		[
			join(fixture.root, "scripts/record-command.ts"),
			"--name",
			"package-consumers-Windows-node20.19.0",
			"--out",
			fixture.store,
			"--",
			process.execPath,
			"-e",
			"console.log(process.env.WEBTRANSPORT_PACKAGE_MATRIX_NODE)",
		],
		{
			cwd: fixture.store,
			env: {
				...fixture.env,
				GITHUB_SHA: fixture.commit,
				WEBTRANSPORT_PACKAGE_MATRIX_NODE: "18.20.4",
			},
			encoding: "utf8",
			timeout: 5000,
		},
	);
	expect(result.status, result.stderr).toBe(0);
	expect(
		result.stdout.trim(),
		"recorded Node version must reach the consumer",
	).toBe("20.19.0");
});
