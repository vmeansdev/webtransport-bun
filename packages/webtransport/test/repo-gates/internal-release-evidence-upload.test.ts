/** Release evidence lifecycle: upload reconciliation, scans and imports. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
	CLI,
	cleanupTemp,
	cli,
	FAKE_TOKEN,
	fetchIwa,
	git,
	makeFixture,
	manifest,
	nativeGates,
	PROMOTE,
	playwrightReport,
	REPO,
	readState,
	readyCandidate,
	releaseDir,
	run,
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

describe("release evidence lifecycle", () => {
	it("upload refuses hand-authored fragment and asset bytes that would fail verify, before any upload", () => {
		const zip = Buffer.from([
			0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x08, 0x00, 1, 2, 3, 4, 5,
			6, 7, 8, 9, 10, 11, 12,
		]).toString("base64");
		const payloads: Record<string, string> = {
			"encoded credential": Buffer.from(
				`LOKALISE_API_TOKEN=${FAKE_TOKEN}`,
			).toString("base64"),
			"environment dump":
				"USER=alice\nLOGNAME=alice\nHOSTNAME=runner-1\nRUNNER_NAME=r\nGITHUB_ACTOR=x",
			"host path": "cache:/opt/actions-runner/_work/repo/file.json",
			"nested archive": zip,
		};
		const reasons: Record<string, string> = {
			"encoded credential": "encoded payload hides credential-shaped value",
			"environment dump": "environment",
			"host path": "embedded absolute path",
			"nested archive": "an archive that cannot be scanned",
		};
		for (const [what, payload] of Object.entries(payloads)) {
			const fixture = makeFixture();
			cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
			const interop = writeTree(temp("wt-evidence-artifact-"), {
				"interop-evidence.json": playwrightReport(),
			});
			writeState(fixture, (state) => {
				state.runs["77"] = runView(
					fixture,
					77,
					{ workflowName: "release" },
					interop,
					"interop-evidence",
				);
			});
			const outDir = join(fixture.root, ".release-evidence", "ci");
			const fragmentPath = join(
				outDir,
				"release-evidence-fragment-release-77-1.json",
			);
			const packaged = cli(
				fixture,
				"fetch",
				"--claim",
				"chromium-native-interop",
				"--id",
				"chromium-native-interop-release-77-1",
				"--run",
				"77",
				"--artifact",
				"interop-evidence",
				"--fragment",
				fragmentPath,
				"--commit",
				fixture.commit,
				"--tag",
				TAG,
				"--out-dir",
				outDir,
			);
			expect(packaged.status, packaged.stderr).toBe(0);
			// Hand-author the published bytes: a report carrying the payload,
			// and a schema-valid fragment whose hashes match it exactly.
			const fragment = JSON.parse(readFileSync(fragmentPath, "utf8")) as {
				entries: {
					asset: string;
					size: number;
					sha256: string;
					files: { name: string; size: number; sha256: string }[];
				}[];
				note?: string;
			};
			const entry = fragment.entries[0] as (typeof fragment.entries)[0];
			const report = playwrightReport() as Record<string, unknown>;
			const bytes = new TextEncoder().encode(
				JSON.stringify({ ...report, errors: [{ message: payload }] }),
			);
			writeFileSync(join(outDir, entry.asset), bytes);
			const digest = createHash("sha256").update(bytes).digest("hex");
			entry.size = bytes.length;
			entry.sha256 = digest;
			entry.files = [
				{
					name: entry.files[0]?.name ?? "interop-evidence.json",
					size: bytes.length,
					sha256: digest,
				},
			];
			writeFileSync(fragmentPath, `${JSON.stringify(fragment, null, 2)}\n`);
			const upload = cli(
				fixture,
				"upload",
				"--fragment",
				fragmentPath,
				"--assets-dir",
				outDir,
				"--create-prerelease",
				"--execute",
			);
			expect(upload.status, what).toBe(1);
			expect(upload.stderr, what).toContain(
				"refusing to publish evidence that fails verification",
			);
			for (const [channel, output] of [
				["stderr", upload.stderr],
				["stdout", upload.stdout],
			] as const) {
				for (const sensitive of [FAKE_TOKEN, payload, ...payload.split("\n")]) {
					expect(
						output,
						what + " asset " + channel + " disclosure",
					).not.toContain(sensitive);
				}
			}
			expect(upload.stderr, what).toContain(reasons[what] as string);
			const calls = readState(fixture).calls.map((c) => `${c[0]} ${c[1]}`);
			expect(calls, what).not.toContain("release upload");
			expect(calls, what).not.toContain("release create");
		}
		// A schema-valid producer string exercises the fragment privacy scan independently of asset validation.
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const interop = writeTree(temp("wt-evidence-artifact-"), {
			"interop-evidence.json": playwrightReport(),
		});
		writeState(fixture, (state) => {
			state.runs["77"] = runView(
				fixture,
				77,
				{ workflowName: "release" },
				interop,
				"interop-evidence",
			);
		});
		const outDir = join(fixture.root, ".release-evidence", "ci");
		const fragmentPath = join(
			outDir,
			"release-evidence-fragment-release-77-1.json",
		);
		const packaged = cli(
			fixture,
			"fetch",
			"--claim",
			"chromium-native-interop",
			"--id",
			"chromium-native-interop-release-77-1",
			"--run",
			"77",
			"--artifact",
			"interop-evidence",
			"--fragment",
			fragmentPath,
			"--commit",
			fixture.commit,
			"--tag",
			TAG,
			"--out-dir",
			outDir,
		);
		expect(packaged.status, packaged.stderr).toBe(0);

		const fragment = JSON.parse(readFileSync(fragmentPath, "utf8")) as {
			entries: [{ producer: { workflow: string } }];
		};
		fragment.entries[0].producer.workflow = Buffer.from(
			`LOKALISE_API_TOKEN=${FAKE_TOKEN}`,
		).toString("base64");
		writeFileSync(fragmentPath, JSON.stringify(fragment));
		const refused = cli(
			fixture,
			"upload",
			"--fragment",
			fragmentPath,
			"--assets-dir",
			outDir,
			"--create-prerelease",
			"--execute",
		);
		expect(refused.status).toBe(1);
		expect(refused.stderr).toContain("privacy scan:");
		expect(refused.stderr).toContain(
			"encoded payload hides credential-shaped value",
		);
		for (const [channel, output] of [
			["stderr", refused.stderr],
			["stdout", refused.stdout],
		] as const) {
			expect(
				output,
				"fragment " + channel + " plaintext disclosure",
			).not.toContain(FAKE_TOKEN);
			expect(
				output,
				"fragment " + channel + " encoded disclosure",
			).not.toContain(fragment.entries[0].producer.workflow);
		}
		const calls = readState(fixture).calls.map((c) => `${c[0]} ${c[1]}`);
		expect(calls).not.toContain("release upload");
		expect(calls).not.toContain("release create");
	});

	it("upload publishes the validated bytes even if the file changes before gh runs", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const artifact = writeTree(
			temp("wt-evidence-native-"),
			nativeGates(fixture.commit),
		);
		writeState(fixture, (state) => {
			state.runs["41"] = runView(
				fixture,
				41,
				{ workflowName: "test" },
				artifact,
				"release-evidence-native-gates",
			);
		});
		const fetched = cli(
			fixture,
			"fetch",
			"--run",
			"41",
			"--artifact",
			"release-evidence-native-gates",
			"--claim",
			"native-local-gates",
		);
		expect(fetched.status, fetched.stderr).toBe(0);
		const entry = manifest(fixture).entries[0] as { asset: string };
		const original = join(
			fixture.root,
			".release-evidence",
			"assets",
			entry.asset,
		);
		const validated = readFileSync(original);
		// Replace the file after upload has validated it and before gh opens
		// it (the fake gh does this during the `release view` that follows
		// validation).
		const forged = JSON.stringify({ token: FAKE_TOKEN });
		writeState(fixture, (state) => {
			Object.assign(state, {
				mutateOnView: { path: original, content: forged },
			});
		});
		const upload = cli(fixture, "upload", "--create-prerelease", "--execute");
		expect(upload.status, upload.stderr).toBe(0);
		expect(readFileSync(original, "utf8")).toBe(forged);
		const state = readState(fixture) as ReturnType<typeof readState> & {
			uploadedBytes: Record<string, string>;
		};
		// gh was handed a staged copy, never the mutable original path ...
		const uploadCall = state.calls.find(
			(c) => c[0] === "release" && c[1] === "upload",
		) as string[];
		expect(uploadCall.some((arg) => arg === original)).toBe(false);
		// ... whose bytes are exactly the validated ones.
		expect(
			Buffer.from(state.uploadedBytes[entry.asset] as string, "base64"),
		).toEqual(validated);
		expect(readFileSync(join(releaseDir(fixture), entry.asset))).toEqual(
			validated,
		);
		expect(cli(fixture, "verify", "--integrity-only").status).toBe(0);
	});

	it("upload withdraws its assets when the release stops being the candidate pre-release mid-upload", () => {
		const cases: [string, Record<string, unknown>, string][] = [
			["promoted", { isPrerelease: false }, "is no longer a pre-release"],
			["frozen", { isImmutable: true }, "became immutable"],
			["drafted", { isDraft: true }, "changed its draft state"],
			[
				"retagged",
				{ tagCommit: "d".repeat(40) },
				`now points to ${"d".repeat(40)}`,
			],
		];
		for (const [what, change, message] of cases) {
			const fixture = makeFixture();
			cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
			expect(fetchIwa(fixture).status).toBe(0);
			writeState(fixture, (state) => {
				Object.assign(state, { afterUpload: change });
			});
			const upload = cli(fixture, "upload", "--create-prerelease", "--execute");
			expect(upload.status, what).toBe(1);
			expect(upload.stderr, what).toContain(
				"could not be verified; every asset it tried to attach was withdrawn",
			);
			expect(upload.stderr, what).toContain(message);
			expect(upload.stderr, what).toContain(
				"withdrawn: evidence-iwa-direct-sockets-iwa-42-1.tar.gz",
			);
			const state = readState(fixture);
			expect(
				state.calls.some((c) => c[0] === "release" && c[1] === "upload"),
				what,
			).toBe(true);
			expect(state.releases[TAG]?.assets, what).toEqual([]);
		}
	});

	it("upload reconciles every failure path after the first upload attempt", () => {
		/** A candidate with two evidence assets ready to upload. */
		const twoAssets = (hooks: Record<string, unknown>) => {
			const fixture = makeFixture();
			cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
			expect(fetchIwa(fixture).status).toBe(0);
			const artifact = writeTree(
				temp("wt-evidence-native-"),
				nativeGates(fixture.commit),
			);
			writeState(fixture, (state) => {
				state.runs["41"] = runView(
					fixture,
					41,
					{ workflowName: "test" },
					artifact,
					"release-evidence-native-gates",
				);
			});
			expect(
				cli(
					fixture,
					"fetch",
					"--run",
					"41",
					"--artifact",
					"release-evidence-native-gates",
					"--claim",
					"native-local-gates",
				).status,
			).toBe(0);
			const names = manifest(fixture).entries.map((e) => e.asset);
			expect(names).toHaveLength(2);
			expect(new Set(names).size).toBe(2);
			writeState(fixture, (state) => {
				Object.assign(state, hooks);
			});
			const upload = cli(fixture, "upload", "--create-prerelease", "--execute");
			const state = readState(fixture);
			const deletes = state.calls
				.filter((c) => c[0] === "release" && c[1] === "delete-asset")
				.map((c) => c[3]);
			return { upload, names, state, deletes };
		};

		// gh attaches the first file, then exits nonzero on the second.
		const partial = twoAssets({ uploadFailAfter: 1 });
		expect(partial.upload.status).toBe(1);
		expect(partial.upload.stderr, "partial reconciliation summary").toContain(
			"no attempted assets remain attached",
		);
		expect(partial.upload.stderr).not.toContain(
			"every asset it tried to attach was withdrawn",
		);
		expect(partial.upload.stderr).toContain("gh release upload failed");
		expect(partial.upload.stderr).toContain(`withdrawn: ${partial.names[0]}`);
		expect(partial.upload.stderr).toContain(
			`not attached: ${partial.names[1]}`,
		);
		expect(new Set(partial.deletes)).toEqual(new Set(partial.names));
		expect(partial.state.releases[TAG]?.assets).toEqual([]);

		// A transient 502 on the read-back is retried; the upload succeeds.
		const transient = twoAssets({ viewFailuresAfterUpload: 1 });
		expect(transient.upload.status, transient.upload.stderr).toBe(0);
		expect(transient.upload.stdout).toContain(
			"release state and every digest verified",
		);
		const uploadIndex = transient.state.calls.findIndex(
			(c) => c[0] === "release" && c[1] === "upload",
		);
		expect(uploadIndex).toBeGreaterThanOrEqual(0);
		expect(
			transient.state.calls
				.slice(uploadIndex + 1)
				.filter((c) => c[0] === "release" && c[1] === "view").length,
		).toBeGreaterThanOrEqual(2);
		expect(transient.deletes).toEqual([]);
		expect(
			transient.state.releases[TAG]?.assets.map((a) => a.name).sort(),
		).toEqual([...transient.names].sort());

		// The read-back never succeeds: the state is unverifiable, so every
		// asset is withdrawn.
		const unreadable = twoAssets({ viewFailuresAfterUpload: 100 });
		expect(unreadable.upload.status).toBe(1);
		expect(unreadable.upload.stderr).toContain(
			"the release could not be read back to verify it",
		);
		expect(new Set(unreadable.deletes)).toEqual(new Set(unreadable.names));
		expect(unreadable.state.releases[TAG]?.assets).toEqual([]);
		expect(unreadable.upload.stderr).not.toContain("STILL ATTACHED");

		// ... and when the deletes fail too, the stranded assets are named.
		const stranded = twoAssets({
			viewFailuresAfterUpload: 100,
			deleteFails: true,
		});
		expect(stranded.upload.status).toBe(1);
		expect(stranded.upload.stderr).toContain(
			"STILL ATTACHED (could not be deleted; remove them by hand now)",
		);
		expect(stranded.upload.stderr, "stranded reconciliation summary").toContain(
			"withdrawal incomplete",
		);
		expect(stranded.upload.stderr).not.toContain(
			"every asset it tried to attach was withdrawn",
		);
		const warning = stranded.upload.stderr
			.split("\n")
			.find((line) => line.includes("STILL ATTACHED"));
		expect(
			warning?.split("): ")[1]?.trim().split(", ").sort(),
			"manual removal list",
		).toEqual([...stranded.names].sort());
		// Each delete was retried.
		for (const name of stranded.names)
			expect(
				stranded.deletes.filter((target) => target === name).length,
			).toBeGreaterThan(1);
		expect(
			stranded.state.releases[TAG]?.assets.map((a) => a.name).sort(),
		).toEqual([...stranded.names].sort());
	});

	it("upload deletes an attached asset whose read-back digest differs and fails", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		expect(fetchIwa(fixture).status).toBe(0);
		writeState(fixture, (state) => {
			Object.assign(state, { corruptUpload: true });
		});
		const upload = cli(fixture, "upload", "--create-prerelease", "--execute");
		expect(upload.status).toBe(1);
		expect(upload.stderr).toContain("does not carry the validated bytes");
		const state = readState(fixture);
		expect(
			state.calls.some((c) => c[0] === "release" && c[1] === "delete-asset"),
		).toBe(true);
		expect(state.releases[TAG]?.assets).toEqual([]);
	});

	/** scripts/parity-evidence.ts's record, one backend, one suite. */
	const parityRecord = (ref: string) => ({
		schemaVersion: 1,
		suite: "parity",
		passed: true,
		commit: "a".repeat(40),
		ref,
		generatedAt: "2026-10-30T19:00:00.000Z",
		platform: { os: "linux", arch: "x64", runtime: "bun" },
		toolchain: { name: "bun", version: "1.3.14" },
		expectedSuites: [
			"packages/webtransport/test/parity/parity-baseline.test.ts",
		],
		backends: [
			{
				backend: "native",
				passed: true,
				problems: [],
				command: [
					"bun",
					"test",
					"packages/webtransport/test/parity/parity-baseline.test.ts",
				],
				env: {
					WEBTRANSPORT_PARITY_BACKEND: "native",
					WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
				},
				exitCode: 0,
				startedAt: "2026-10-30T18:59:50.000Z",
				finishedAt: "2026-10-30T18:59:57.000Z",
				durationMs: 7000,
				reporter: { format: "junit", bytes: 1024, sha256: "b".repeat(64) },
				totals: { tests: 1, passed: 1, failed: 0, skipped: 0 },
				suites: [
					{
						file: "packages/webtransport/test/parity/parity-baseline.test.ts",
						tests: 1,
						passed: 1,
						failed: 0,
						skipped: 0,
						durationMs: 250,
						cases: [
							{
								describe: ["parity baseline (Phase 0) [native]"],
								name: "ready resolves",
								status: "passed",
								line: 12,
								durationMs: 1.5,
							},
						],
					},
				],
			},
		],
	});

	it("scan gates release files attached outside upload", () => {
		const dir = temp("wt-evidence-scan-");
		writeFileSync(
			join(dir, "parity-evidence.json"),
			JSON.stringify(parityRecord("v1.0.0-rc.2")),
		);
		const scan = (schema: string) =>
			spawnSync(
				process.execPath,
				[CLI, "scan", "--schema", schema, "--input", dir],
				{ encoding: "utf8" },
			);
		expect(scan("parity-evidence").status).toBe(0);
		writeFileSync(
			join(dir, "parity-evidence.json"),
			JSON.stringify(parityRecord("cache:/opt/actions-runner/_work/x/y")),
		);
		const leak = scan("parity-evidence");
		expect(leak.status).toBe(1);
		expect(leak.stderr).toContain("refusing to publish");
		expect(leak.stderr, "parity privacy reason").toContain(
			"embedded absolute path",
		);
		for (const out of [leak.stderr, leak.stdout])
			expect(out, "parity path disclosure").not.toContain(
				"/opt/actions-runner/_work/x/y",
			);
		writeFileSync(
			join(dir, "interop-evidence.json"),
			JSON.stringify(playwrightReport()),
		);
		rmSync(join(dir, "parity-evidence.json"));
		expect(scan("playwright-report").status).toBe(0);
	});

	it("imports a CI fragment attached to the pre-release into the manifest", () => {
		const fixture = makeFixture();
		cli(fixture, "bind", "--commit", fixture.commit, "--tag", TAG);
		const interop = writeTree(temp("wt-evidence-artifact-"), {
			"interop-evidence.json": playwrightReport(),
		});
		writeState(fixture, (state) => {
			state.runs["77"] = runView(
				fixture,
				77,
				{ workflowName: "release" },
				interop,
				"interop-evidence",
			);
		});
		const outDir = join(fixture.root, ".release-evidence", "ci");
		const fragment = join(
			outDir,
			"release-evidence-fragment-release-77-1.json",
		);
		const packaged = cli(
			fixture,
			"fetch",
			"--claim",
			"chromium-native-interop",
			"--id",
			"chromium-native-interop-release-77-1",
			"--run",
			"77",
			"--artifact",
			"interop-evidence",
			"--workflow",
			"release",
			"--repo",
			REPO,
			"--fragment",
			fragment,
			"--commit",
			fixture.commit,
			"--tag",
			TAG,
			"--out-dir",
			outDir,
		);
		expect(packaged.status, packaged.stderr).toBe(0);
		expect(manifest(fixture).entries).toEqual([]);
		mkdirSync(join(fixture.store, "rel"), { recursive: true });
		writeState(fixture, (state) => {
			state.releases[TAG] = {
				dir: join(fixture.store, "rel"),
				isPrerelease: true,
				assets: [],
			};
		});
		const uploaded = cli(
			fixture,
			"upload",
			"--fragment",
			fragment,
			"--assets-dir",
			outDir,
			"--execute",
		);
		expect(uploaded.status, uploaded.stderr).toBe(0);
		expect(
			readState(fixture)
				.releases[TAG]?.assets.map((a) => a.name)
				.sort(),
		).toEqual([
			"evidence-chromium-native-interop-release-77-1.json",
			"release-evidence-fragment-release-77-1.json",
		]);
		const imported = cli(fixture, "import", "--from-release");
		expect(imported.status, imported.stderr).toBe(0);
		expect(manifest(fixture).entries.map((e) => e.id)).toEqual([
			"chromium-native-interop-release-77-1",
		]);
		const before = manifest(fixture);
		const repeated = cli(fixture, "import", "--from-release");
		expect(repeated.status, repeated.stderr).toBe(0);
		expect(manifest(fixture)).toEqual(before);
		expect(repeated.stdout).toContain("imported 0 new entries");
	});

	it("promote accepts an evidence-record-only descendant and refuses other drift", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		git(fixture.root, "add", "docs");
		git(fixture.root, "commit", "-q", "-m", "record evidence");
		const recordOnly = run(
			fixture,
			PROMOTE,
			"--root",
			fixture.root,
			"--dry-run",
		);
		expect(recordOnly.status, recordOnly.stderr).toBe(0);
		writeFileSync(
			join(fixture.root, "packages", "webtransport", "index.ts"),
			"export {};\n",
		);
		git(fixture.root, "add", "packages");
		git(fixture.root, "commit", "-q", "-m", "code change");
		const drift = run(fixture, PROMOTE, "--root", fixture.root, "--dry-run");
		expect(drift.status).toBe(1);
		expect(drift.stderr).toContain("beyond the evidence record");
	});
});
