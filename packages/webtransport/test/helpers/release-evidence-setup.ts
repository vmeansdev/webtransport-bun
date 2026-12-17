import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { RegisteredClaim } from "../../../../scripts/release-claims.ts";
import { cargoFuzzTargets } from "../../../../tools/fuzz/targets.ts";
// Independent, reviewed snapshots of the pinned Playwright --list identities.
// Never regenerate the test oracle from the release validator's registry.
import browserFixtures from "./release-evidence-browser-cases.json";

export const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
export const CLI = join(PROJECT_ROOT, "scripts", "release-evidence.ts");
export const PROMOTE = join(
	PROJECT_ROOT,
	"scripts",
	"promote-release-status.ts",
);
export const FAKE_GH = join(import.meta.dir, "release-evidence-fake-gh.ts");
export const REPO = "example/webtransport-bun";
export const TAG = "v1.0.0-rc.2";
// Assembled at runtime so the literal never sits in the source as a token.
export const FAKE_TOKEN = ["ghp", "_", "abcdefghijklmnopqrstuvwxyz0123"].join(
	"",
);

const roots: string[] = [];
export function cleanupTemp() {
	for (const root of roots.splice(0))
		rmSync(root, { recursive: true, force: true });
}

export function temp(prefix: string): string {
	const dir = mkdtempSync(join(tmpdir(), prefix));
	roots.push(dir);
	return dir;
}

export function git(root: string, ...args: string[]): string {
	const result = spawnSync(
		"git",
		[
			"-c",
			"user.name=fixture",
			"-c",
			"user.email=fixture@example.invalid",
			"-c",
			"commit.gpgsign=false",
			...args,
		],
		{ cwd: root, encoding: "utf8" },
	);
	if (result.status !== 0)
		throw new Error(`git ${args.join(" ")}: ${result.stderr}`);
	return result.stdout.trim();
}

/** Workflow files committed in every fixture candidate: the registered
 * producers below name them by path and pin their sha256. */
export const FIXTURE_WORKFLOWS: Record<string, string> = {
	".github/workflows/test.yml": `name: test
on: push
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: release-evidence-native-gates-\${{ matrix.os }}
`,
	".github/workflows/iwa.yml": `name: IWA
on: workflow_dispatch
jobs:
  iwa-interop:
    name: IWA Browser Server (Direct Sockets)
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: iwa-proof-\${{ github.sha }}
`,
	".github/workflows/fuzz.yml": `name: fuzz
on: workflow_dispatch
jobs:
  fuzz:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: fuzz-evidence
`,
	".github/workflows/release.yml": `name: release
on: push
jobs:
  interop:
    name: Interop (Chromium)
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: interop-evidence
  fuzz:
    name: Fuzz smoke (blocking)
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: fuzz-evidence
`,
	".github/workflows/scratch.yml": `name: scratch
on: workflow_dispatch
jobs:
  anything:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: fuzz-evidence
`,
};

export function producer(workflow: string, jobs: string[], artifact: string) {
	const path = `.github/workflows/${workflow}`;
	return {
		workflow: path,
		workflowSha256: createHash("sha256")
			.update(FIXTURE_WORKFLOWS[path] as string)
			.digest("hex"),
		jobs,
		artifact,
	};
}

/** Each workflow's run as the fake Actions API reports it. */
export const FIXTURE_RUNS: Record<
	string,
	{ path: string; jobs: { name: string; status: string; conclusion: string }[] }
> = {
	test: {
		path: ".github/workflows/test.yml",
		jobs: [
			{
				name: "test (ubuntu-latest, 1.3.14)",
				status: "completed",
				conclusion: "success",
			},
		],
	},
	IWA: {
		path: ".github/workflows/iwa.yml",
		jobs: [
			{
				name: "IWA Browser Server (Direct Sockets)",
				status: "completed",
				conclusion: "success",
			},
		],
	},
	fuzz: {
		path: ".github/workflows/fuzz.yml",
		jobs: [{ name: "fuzz", status: "completed", conclusion: "success" }],
	},
	release: {
		path: ".github/workflows/release.yml",
		jobs: [
			{
				name: "Interop (Chromium)",
				status: "completed",
				conclusion: "success",
			},
			{
				name: "Fuzz smoke (blocking)",
				status: "completed",
				conclusion: "success",
			},
		],
	},
	scratch: {
		path: ".github/workflows/scratch.yml",
		jobs: [{ name: "anything", status: "completed", conclusion: "success" }],
	},
};

export const REGISTRY: { schemaVersion: 1; claims: RegisteredClaim[] } = {
	schemaVersion: 1,
	claims: [
		{
			id: "native-local-gates",
			surface: "native",
			gaRequired: true,
			proof: {
				kind: "command-records",
				requiredCommands: [
					["cargo", "test", "--workspace"],
					[
						"bun",
						"scripts/test-parallel.ts",
						"packages",
						"--ignore",
						"**/test/wasm/**",
					],
				],
				files: [
					{ match: "commands/*.json", schema: "command-record" },
					{ match: "summary.json", schema: "command-summary" },
				],
			},
			producers: [
				producer("test.yml", ["test"], "release-evidence-native-gates*"),
			],
		},
		{
			id: "iwa-direct-sockets",
			surface: "wasm",
			gaRequired: true,
			proof: {
				kind: "iwa-proof",
				files: [{ match: "evidence*.json", schema: "iwa-evidence" }],
			},
			producers: [producer("iwa.yml", ["iwa-interop"], "iwa-proof-*")],
		},
		{
			id: "fuzz-gates",
			surface: "release",
			gaRequired: false,
			proof: {
				kind: "fuzz-release-smoke",
				files: [{ match: "release-smoke.json", schema: "fuzz-release-smoke" }],
			},
			producers: [
				producer("fuzz.yml", ["fuzz"], "fuzz-evidence"),
				producer("release.yml", ["fuzz"], "fuzz-evidence"),
			],
		},
		{
			id: "chromium-native-interop",
			surface: "native",
			gaRequired: false,
			proof: {
				kind: "playwright-report",
				minExpected: 1,
				files: [{ match: "*.json", schema: "playwright-report" }],
			},
			producers: [producer("release.yml", ["interop"], "interop-evidence")],
		},
	],
};

export function registered(id: string): RegisteredClaim {
	const found = REGISTRY.claims.find((claim) => claim.id === id);
	if (!found) throw new Error(`fixture claim ${id} is missing`);
	return found;
}

export type StatusFixture = {
	schemaVersion: number;
	candidate: { commit: string | null; readiness: string };
	claims: {
		id: string;
		surface: string;
		status: string;
		evidenceIds: string[];
		gaRequired: boolean;
	}[];
};

export function statusFixture(): StatusFixture {
	return {
		schemaVersion: 2,
		candidate: { commit: null, readiness: "pending" },
		claims: REGISTRY.claims.map((claim) => ({
			id: claim.id,
			surface: claim.surface,
			status: "pending",
			evidenceIds: [],
			gaRequired: claim.gaRequired,
		})),
	};
}

export type Fixture = {
	root: string;
	commit: string;
	statePath: string;
	store: string;
	env: Record<string, string>;
};

export function makeFixture(version = "1.0.0"): Fixture {
	const root = temp("wt-evidence-repo-");
	mkdirSync(join(root, "docs"), { recursive: true });
	mkdirSync(join(root, "packages", "webtransport"), { recursive: true });
	writeFileSync(
		join(root, "packages", "webtransport", "package.json"),
		JSON.stringify({ version }),
	);
	writeFileSync(
		join(root, "docs", "release-claims.json"),
		`${JSON.stringify(REGISTRY, null, "\t")}\n`,
	);
	writeFileSync(
		join(root, "docs", "release-status.json"),
		`${JSON.stringify(statusFixture(), null, "\t")}\n`,
	);
	writeFileSync(
		join(root, "docs", "release-evidence-manifest.json"),
		`${JSON.stringify(
			{
				schemaVersion: 1,
				repository: REPO,
				packageVersion: null,
				candidate: { commit: null, tag: null },
				claimRegistrySha256: null,
				promotion: null,
				entries: [],
			},
			null,
			"\t",
		)}\n`,
	);
	writeFileSync(join(root, ".gitignore"), ".release-evidence/\n");
	writeTree(root, FIXTURE_WORKFLOWS);
	git(root, "init", "-q");
	git(root, "add", ".");
	git(root, "commit", "-q", "-m", "candidate");
	const commit = git(root, "rev-parse", "HEAD");
	const store = temp("wt-evidence-gh-");
	const statePath = join(store, "state.json");
	writeFileSync(
		statePath,
		JSON.stringify({
			repo: REPO,
			tags: { [TAG]: commit },
			releases: {},
			runs: {},
			storeDir: store,
			calls: [],
		}),
	);
	const env: Record<string, string> = {
		...(process.env as Record<string, string>),
		RELEASE_EVIDENCE_GH: JSON.stringify([process.execPath, FAKE_GH]),
		RELEASE_EVIDENCE_RETRY_MS: "1",
		FAKE_GH_STATE: statePath,
	};
	for (const key of ["GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_SHA"])
		delete env[key];
	return { root, commit, statePath, store, env };
}

export function run(fixture: Fixture, script: string, ...args: string[]) {
	return spawnSync(process.execPath, [script, ...args], {
		cwd: fixture.root,
		env: fixture.env,
		encoding: "utf8",
	});
}

export function cli(fixture: Fixture, ...args: string[]) {
	return run(
		fixture,
		CLI,
		args[0] as string,
		...args.slice(1),
		"--root",
		fixture.root,
	);
}

export type FakeRelease = {
	dir: string;
	isPrerelease: boolean;
	omitDigests?: boolean;
	assets: { name: string; size: number; digest: string }[];
};

export function readState(fixture: Fixture) {
	return JSON.parse(readFileSync(fixture.statePath, "utf8")) as {
		tags: Record<string, string>;
		releases: Record<string, FakeRelease>;
		runs: Record<string, unknown>;
		calls: string[][];
	};
}

export function writeState(
	fixture: Fixture,
	mutate: (state: ReturnType<typeof readState>) => void,
) {
	const state = readState(fixture);
	mutate(state);
	writeFileSync(fixture.statePath, JSON.stringify(state));
}

export function manifest(fixture: Fixture) {
	return JSON.parse(
		readFileSync(
			join(fixture.root, "docs", "release-evidence-manifest.json"),
			"utf8",
		),
	) as {
		candidate: { commit: string | null; tag: string | null };
		packageVersion: string | null;
		claimRegistrySha256: string | null;
		promotion: { assets: { name: string }[] } | null;
		entries: {
			id: string;
			asset: string;
			claimIds: string[];
			sha256: string;
			files: { name: string }[];
			producer: Record<string, unknown>;
		}[];
	};
}

export function writeTree(
	base: string,
	files: Record<string, unknown>,
): string {
	for (const [name, body] of Object.entries(files)) {
		const path = join(base, name);
		mkdirSync(join(path, ".."), { recursive: true });
		writeFileSync(
			path,
			typeof body === "string" ? body : JSON.stringify(body, null, 2),
		);
	}
	return base;
}

export function inputDir(fixture: Fixture, name: string): string {
	const dir = join(fixture.root, ".release-evidence", "inputs", name);
	mkdirSync(dir, { recursive: true });
	return dir;
}

// ---- realistic producer payloads ------------------------------------------

export function commandRecord(commit: string, name: string, command: string[]) {
	return {
		schemaVersion: 1,
		kind: "command",
		name,
		commit,
		platform: { os: "linux", arch: "x64", runtime: "bun" },
		toolchain: { name: "bun", version: "1.3.14" },
		command,
		exitCode: 0,
		startedAt: "2026-10-29T10:00:00.000Z",
		finishedAt: "2026-10-29T10:05:00.000Z",
		artifactSha256: createHash("sha256").update(name).digest("hex"),
	};
}

export function nativeGates(commit: string) {
	return {
		"commands/cargo-test-Linux.json": commandRecord(
			commit,
			"cargo-test-Linux",
			["cargo", "test", "--workspace"],
		),
		"commands/bun-test-Linux.json": commandRecord(commit, "bun-test-Linux", [
			"bun",
			"scripts/test-parallel.ts",
			"packages",
			"--ignore",
			"**/test/wasm/**",
		]),
		"summary.json": {
			schemaVersion: 1,
			kind: "summary",
			commit,
			generatedAt: "2026-10-29T10:06:00.000Z",
			recordCount: 2,
			records: ["cargo-test-Linux", "bun-test-Linux"].map((name) => ({
				name,
				path: `commands/${name}.json`,
				artifactSha256: createHash("sha256").update(name).digest("hex"),
			})),
		},
	};
}

export function iwaEvidence(
	commit: string,
	browserChannel = "playwright-chromium",
) {
	return {
		schemaVersion: 2,
		status: "passed",
		executionIdentity: "browser-iwa-direct-sockets",
		protocol: "isolated-app:",
		crossOriginIsolated: true,
		directSockets: true,
		functional: {
			datagram: "iwa-datagram",
			bidi: "iwa-bidi",
			uni: "iwa-uni",
			resetCode: 37,
			stopSendingCode: 41,
			peerClose: { code: 4100 },
		},
		reconnects: Array.from({ length: 8 }, (_, i) => ({
			attempt: i + 1,
			payload: `iwa-reconnect-${i + 1}`,
		})),
		certificateRotation: {
			oldPinRejected: true,
			oldHash: createHash("sha256")
				.update(`old pin ${browserChannel}`)
				.digest("hex"),
			newHash: createHash("sha256")
				.update(`new pin ${browserChannel}`)
				.digest("hex"),
			payload: "iwa-rotated-cert",
		},
		sourceCommit: commit,
		signedBundleSha256: createHash("sha256").update("bundle").digest("hex"),
		browserVersion: "142.0.7444.0",
		browserChannel,
		browserExecutable: null,
		localNetworkPermission: "pregranted-for-automated-proof",
		playwrightVersion: "1.58.2",
	};
}

export function iwaEvidencePair(commit: string) {
	return {
		"evidence.json": iwaEvidence(commit, "playwright-chromium"),
		"evidence-chrome-beta.json": iwaEvidence(commit, "chrome-beta"),
	};
}

/** Test-only report for the fake GitHub Actions run and proof mutations. */
export function fuzzSmoke() {
	const cargo = ["rustup", "run", "1.100.1", "cargo"];
	const crashRoot = ".release-evidence/fuzz/crashes";
	const result = (
		command: string[],
		stdout: string,
		stderr: string,
		durationMs: number,
		timeoutMs: number,
	) => ({
		command,
		exitCode: 0,
		stdout,
		stderr,
		stdoutBytes: Buffer.byteLength(stdout),
		stderrBytes: Buffer.byteLength(stderr),
		durationMs,
		timeoutMs,
		timedOut: false,
		timeoutSignal: null as string | null,
		drainTimeoutMs: 2000,
		drainDurationMs: 0.1,
		drainTimedOut: false,
	});
	return {
		createdAt: "2026-10-29T10:00:00.000Z",
		fixedDurationSecs: 30,
		toolchain: {
			rust: "1.100.1",
			cargo: "cargo 1.100.1 (f2d3ce0bd 2026-03-21)",
			cargoFuzz: "cargo-fuzz 0.13.1",
			llvmSymbolizer: "[redacted-host-path]",
		},
		corpora: cargoFuzzTargets.map(({ name, corpus, seeds }) => ({
			target: String(name),
			files: seeds.map((seed) => ({
				path: `tools/fuzz/corpora/${corpus}/${seed}`,
				bytes: 12,
			})),
		})),
		commandResults: [
			...cargoFuzzTargets.map(({ name, corpus }) =>
				result(
					[
						...cargo,
						"fuzz",
						"run",
						name,
						"--fuzz-dir",
						".",
						"--sanitizer",
						"none",
						`<repo>/tools/fuzz/corpora/${corpus}`,
						"--",
						"-max_total_time=30",
						`-artifact_prefix=<repo>/${crashRoot}/${name}/`,
						"-timeout=10",
						"-rss_limit_mb=4096",
						"-print_final_stats=1",
					],
					"",
					"Done 31000 runs in 31 second(s)\nstat::number_of_executed_units: 31000",
					31_150,
					60_000,
				),
			),
			result(
				[
					...cargo,
					"test",
					"--manifest-path",
					"crates/wasm/Cargo.toml",
					"parsers_never_panic",
					"--",
					"--nocapture",
				],
				[
					"running 2 tests",
					"test h3::tests::parsers_never_panic_on_random_input ... ok",
					"test h3::tests::parsers_never_panic_on_structured_adversarial_input ... ok",
					"test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 517 filtered out; finished in 0.22s",
				].join("\n"),
				"",
				400,
				60_000,
			),
			result(
				[
					"bun",
					"test",
					"packages/webtransport/test/wasm/limits/wasm-limits.test.ts",
					"--test-name-pattern",
					"WASM event decoder property harness",
				],
				"bun test v1.4.5 (a7733435c)",
				[
					"(pass) wasm resource governor (WASM limits) > WASM event decoder property harness ignores arbitrary and malformed payloads without throwing [2.16ms]",
					"(pass) wasm resource governor (WASM limits) > WASM event decoder property harness preserves host-token release on unhandled datagrams and null events [0.09ms]",
					" 2 pass",
					" 6 filtered out",
					" 0 fail",
					"Ran 2 tests across 1 file. [21.00ms]",
				].join("\n"),
				25,
				30_000,
			),
		],
		crashRoot,
		failures: [] as string[],
	};
}

/** Shape of a real Playwright 1.58 JSON report (sanitized). */
export function playwrightReport(id = "chromium-native-interop") {
	const lane = browserFixtures[id as keyof typeof browserFixtures];
	if (!lane) throw new Error("unknown browser lane");

	return {
		config: {
			configFile: `<repo>/tools/interop/${lane.config}`,
			rootDir: "<repo>/tools/interop/tests",
			forbidOnly: false,
			fullyParallel: false,
			globalSetup: null,
			globalTeardown: null,
			globalTimeout: 0,
			grep: {},
			grepInvert: null,
			maxFailures: 0,
			metadata: { actualWorkers: 1 },
			preserveOutput: "always",
			projects: [
				{
					outputDir: "<repo>/tools/interop/test-results",
					repeatEach: 1,
					retries: 0,
					metadata: { actualWorkers: 1 },
					id: lane.project,
					name: lane.project,
					testDir: "<repo>/tools/interop/tests",
					testIgnore: [],
					testMatch: ["**/*.@(spec|test).?(c|m)[jt]s?(x)"],
					timeout: 30000,
				},
			],
			quiet: false,
			reporter: [
				["json", { outputFile: "interop-evidence.json" }],
				[
					"<repo>/tools/interop/evidence-sanitizer.ts",
					{ outputFile: "interop-evidence.json" },
				],
			],
			reportSlowTests: { max: 5, threshold: 300000 },
			runAgents: "none",
			shard: null,
			tags: [],
			updateSnapshots: "missing",
			updateSourceMethod: "patch",
			version: "1.58.2",
			workers: 1,
			webServer: {
				command: lane.command,
				name: "interop-webserver",
				cwd: "<repo>/tools/interop",
				url: "http://127.0.0.1:4434",
				env: {
					WEBTRANSPORT_INTEROP_HOST: "127.0.0.1",
					WT_IDLE_TIMEOUT_MS: "5000",
				},
				reuseExistingServer: false,
				timeout: 30000,
			},
		},
		suites: [
			{
				title: "interop.pw.ts",
				file: "interop.pw.ts",
				column: 0,
				line: 0,
				specs: [],
				suites: [
					{
						title: "Chromium native interop",
						file: "interop.pw.ts",
						line: 5,
						column: 6,
						specs: lane.cases.map(
							({ file, title, id, line, column }, index) => ({
								title,
								ok: true,
								tags: [],
								tests: [
									{
										timeout: 30000,
										annotations: [],
										expectedStatus: "passed",
										projectId: lane.project,
										projectName: lane.project,
										results: [
											{
												workerIndex: 0,
												parallelIndex: 0,
												status: "passed",
												duration: 412,
												errors: [],
												stdout: [{ text: "datagram echo ok (64 bytes)\n" }],
												stderr: [],
												retry: 0,
												startTime: new Date(
													Date.parse("2026-10-30T10:54:50.679Z") + index * 500,
												).toISOString(),
												annotations: [],
												attachments: [],
											},
										],
										status: "expected",
									},
								],
								id,
								file,
								line,
								column,
							}),
						),
					},
				],
			},
		],
		errors: [],
		stats: {
			startTime: "2026-10-30T10:54:49.978Z",
			duration: 1500 + lane.cases.length * 500,
			expected: lane.cases.length,
			skipped: 0,
			unexpected: 0,
			flaky: 0,
		},
	};
}

export function packageLocal(
	fixture: Fixture,
	claim: string,
	id: string,
	dir: string,
) {
	return cli(
		fixture,
		"package",
		"--claim",
		claim,
		"--id",
		id,
		"--input",
		dir,
		"--local",
		"fixture operator run",
	);
}

export function passClaims(fixture: Fixture, bindings: Record<string, string>) {
	editStatus(fixture, (status) => {
		for (const claim of status.claims) {
			const id = bindings[claim.id];
			if (id) {
				claim.status = "passed";
				claim.evidenceIds = [id];
			}
		}
	});
}

export function editStatus(
	fixture: Fixture,
	mutate: (status: StatusFixture) => void,
) {
	const path = join(fixture.root, "docs", "release-status.json");
	const status = JSON.parse(readFileSync(path, "utf8")) as StatusFixture;
	mutate(status);
	writeFileSync(path, `${JSON.stringify(status, null, "\t")}\n`);
}

/** Bind, package both GA claims' evidence, publish the pre-release, pass
 * the claims. */
export function readyCandidate(fixture: Fixture, tag = TAG) {
	const bound = cli(fixture, "bind", "--commit", fixture.commit, "--tag", tag);
	expect(bound.status, bound.stderr).toBe(0);
	// Tool output comes from the Actions run that produced it.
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
	let result = cli(
		fixture,
		"fetch",
		"--run",
		"41",
		"--artifact",
		"release-evidence-native-gates",
		"--claim",
		"native-local-gates",
		"--id",
		"native-local-gates-test-41-1",
	);
	expect(result.status, result.stderr).toBe(0);
	// IWA evidence is machine-produced too: iwa.yml's artifact, never --local.
	result = fetchIwa(fixture);
	expect(result.status, result.stderr).toBe(0);
	result = cli(fixture, "upload", "--create-prerelease", "--execute");
	expect(result.status, result.stderr).toBe(0);
	passClaims(fixture, {
		"native-local-gates": "native-local-gates-test-41-1",
		"iwa-direct-sockets": "iwa-direct-sockets-iwa-42-1",
	});
}

/** Publish an extra asset on the candidate pre-release, as anyone with write
 * access could. */
export function attach(fixture: Fixture, name: string, body: unknown) {
	const data =
		typeof body === "string" ? body : `${JSON.stringify(body, null, 2)}\n`;
	writeFileSync(join(releaseDir(fixture), name), data);
	writeState(fixture, (state) => {
		state.releases[TAG]?.assets.push({
			name,
			size: Buffer.byteLength(data),
			digest: `sha256:${createHash("sha256").update(data).digest("hex")}`,
		});
	});
}

export function releaseDir(fixture: Fixture): string {
	return readState(fixture).releases[TAG]?.dir as string;
}

export function runView(
	fixture: Fixture,
	id: number,
	overrides: Record<string, unknown> = {},
	artifact?: string,
	artifactName = "fuzz-evidence",
) {
	const workflowName = String(overrides.workflowName ?? "fuzz");
	const workflow = FIXTURE_RUNS[workflowName];
	if (!workflow) throw new Error(`no fixture workflow ${workflowName}`);
	return {
		databaseId: id,
		event: "push",
		headSha: fixture.commit,
		status: "completed",
		conclusion: "success",
		url: `https://github.com/${REPO}/actions/runs/${id}`,
		workflowName,
		path: workflow.path,
		attempt: 1,
		jobs: workflow.jobs,
		artifacts: artifact ? { [artifactName]: artifact } : {},
		...overrides,
	};
}

/** IWA evidence the way iwa.yml uploads it, fetched from that run. */
export function fetchIwa(fixture: Fixture, runId = 42) {
	const artifact = temp("wt-evidence-iwa-");
	writeTree(join(artifact, ".release-evidence", "iwa"), {
		...iwaEvidencePair(fixture.commit),
		"origin.txt": "isolated-app://fixture\n",
	});
	const name = `iwa-proof-${fixture.commit}`;
	writeState(fixture, (state) => {
		state.runs[String(runId)] = runView(
			fixture,
			runId,
			{ workflowName: "IWA" },
			artifact,
			name,
		);
	});
	return cli(
		fixture,
		"fetch",
		"--run",
		String(runId),
		"--artifact",
		name,
		"--select",
		".release-evidence/iwa/evidence.json",
		"--select",
		".release-evidence/iwa/evidence-chrome-beta.json",
		"--redact-host-paths",
		"--claim",
		"iwa-direct-sockets",
		"--id",
		`iwa-direct-sockets-iwa-${runId}-1`,
	);
}
