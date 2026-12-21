import { describe, expect, it } from "bun:test";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
	gh,
	PROJECT_ROOT,
	parseWorkflow,
	RELEASE_TOOLCHAIN,
	RELEASE_WORKFLOW,
	TEST_WORKFLOW,
	WEBTRANSPORT_PACKAGE_JSON,
} from "../helpers/actions-policy-setup";

function workflow(name: string) {
	return parseWorkflow(
		readFileSync(join(PROJECT_ROOT, ".github", "workflows", name), "utf8"),
	);
}

const NODE_PIN = "actions/setup-node@49933ea5288caeca8642d1e84afbd3f7d6820020";
const NODE_VERSION = "24.17.0";
const LIFECYCLE_ENV = "WEBTRANSPORT_FIXTURE_LIFECYCLE";

type ParsedSteps = Array<Record<string, unknown>>;

// The shared helper's parsed-workflow type predates the global permissions
// block; extend it properly with the optional field instead of casting at the
// use site.
type ParsedWorkflowDoc = ReturnType<typeof parseWorkflow> & {
	permissions?: Record<string, unknown>;
};

/** The order, pin, condition and diagnostic-env contract every full-suite
 * job must satisfy. Returns human-readable violations; empty means compliant. */
function fullSuitePlacementFailures(
	steps: ParsedSteps,
	suite: string,
	anchor?: string,
): string[] {
	const suiteIndex = steps.findIndex((step) => step.name === suite);
	if (suiteIndex < 0) return [`${suite}: full suite step missing`];
	const anchorIndex =
		anchor === undefined
			? suiteIndex
			: steps.findIndex((step) => step.name === anchor);
	if (anchorIndex < 0) return [`${suite}: anchor step ${anchor} missing`];
	const nodeIndex = steps.findIndex((step) => step.uses === NODE_PIN);
	const nodeStep = nodeIndex < 0 ? undefined : steps[nodeIndex];
	if (nodeStep === undefined)
		return [`${suite}: pinned setup-node step missing`];
	const failures: string[] = [];
	if (nodeStep.if !== undefined)
		failures.push(`${suite}: setup-node must run unconditionally`);
	const options = nodeStep.with as Record<string, unknown> | undefined;
	if (
		options?.["node-version"] !== NODE_VERSION ||
		Object.keys(options ?? {}).length !== 1
	)
		failures.push(
			`${suite}: setup-node must pin exactly node-version ${NODE_VERSION}`,
		);
	if (nodeIndex !== anchorIndex - 1)
		failures.push(
			`${suite}: setup-node must sit immediately before ${anchor ?? suite}`,
		);
	if (anchor !== undefined && suiteIndex !== anchorIndex + 1)
		failures.push(`${suite}: suite must stay directly after ${anchor}`);
	const suiteStep = steps[suiteIndex];
	if (suiteStep === undefined) return [`${suite}: full suite step missing`];
	const env = suiteStep.env as Record<string, unknown> | undefined;
	if (env?.[LIFECYCLE_ENV] !== "1")
		failures.push(`${suite}: ${LIFECYCLE_ENV} must be set step-locally`);
	for (const [index, step] of steps.entries())
		if (
			index !== suiteIndex &&
			(step.env as Record<string, unknown> | undefined)?.[LIFECYCLE_ENV] !==
				undefined
		)
			failures.push(
				`${suite}: ${LIFECYCLE_ENV} must stay off every other step`,
			);
	return failures;
}

const FULL_SUITES: Array<{
	file: string;
	job: string;
	suite: string;
	anchor?: string;
}> = [
	{ file: "test.yml", job: "test", suite: "Unit tests" },
	{
		file: "test.yml",
		job: "wasm",
		suite: "Full package suite on the minimum supported Bun",
		anchor: "Set up the minimum supported Bun",
	},
	{ file: "coverage.yml", job: "coverage", suite: "Bun coverage" },
	{ file: "release.yml", job: "coverage", suite: "Bun coverage" },
];

describe("CI compatibility and release gates", () => {
	for (const [file, job, name] of [
		["test.yml", "test", "Unit tests"],
		["test.yml", "wasm", "Full package suite on the minimum supported Bun"],
		["coverage.yml", "coverage", "Bun coverage"],
		["release.yml", "coverage", "Bun coverage"],
	] as const) {
		it(`bounds the full test pool in ${file} / ${job}`, () => {
			const step = workflow(file).jobs?.[job]?.steps?.find(
				(s) => s.name === name,
			);
			expect(step?.run).toContain("bun scripts/test-parallel.ts packages");
			expect(step?.["timeout-minutes"]).toBe(10);
			expect(step).not.toHaveProperty("continue-on-error");
			expect(step).not.toHaveProperty("if");
		});
	}

	for (const target of FULL_SUITES) {
		it(`installs pinned Node ${NODE_VERSION} unconditionally before ${target.file} / ${target.job}`, () => {
			const parsed = workflow(target.file).jobs?.[target.job];
			expect(parsed?.env).not.toHaveProperty(LIFECYCLE_ENV);
			expect(
				fullSuitePlacementFailures(
					parsed?.steps ?? [],
					target.suite,
					target.anchor,
				),
			).toEqual([]);
		});
	}

	it("counts the fixture lifecycle diagnostic env on exactly the four full-suite steps", () => {
		for (const [file, count] of [
			["test.yml", 2],
			["coverage.yml", 1],
			["release.yml", 1],
		] as const)
			expect(
				readFileSync(
					join(PROJECT_ROOT, ".github", "workflows", file),
					"utf8",
				).split(LIFECYCLE_ENV).length - 1,
				`${file} diagnostic env occurrences`,
			).toBe(count);
	});

	it("causally rejects suite order, Node pin, conditions and missing diagnostics", () => {
		const mutate = (
			document: string,
			search: string,
			replacement: string,
		): string => {
			if (!document.includes(search))
				throw new Error(`missing workflow anchor: ${search.slice(0, 60)}`);
			return document.replace(search, replacement);
		};
		const nodeBlock = `      - uses: ${NODE_PIN} # v4 resolved 2026-07-22\n        with:\n          node-version: "${NODE_VERSION}"\n`;
		const nodeBeforeUnitTests = nodeBlock + "      - name: Unit tests\n";
		if (TEST_WORKFLOW.split(nodeBeforeUnitTests).length - 1 !== 1)
			throw new Error(
				"expected exactly one unconditional Node step directly before Unit tests",
			);
		const testSteps = (document: string): ParsedSteps =>
			parseWorkflow(document).jobs?.test?.steps ?? [];
		const wasmTarget = FULL_SUITES[1];
		if (wasmTarget === undefined)
			throw new Error("missing minimum-Bun full-suite placement target");
		const wasmSteps = (document: string): ParsedSteps =>
			parseWorkflow(document).jobs?.wasm?.steps ?? [];

		// Causal order control: move the Node step behind the Unit tests run.
		const suiteRunTail = "          --ignore '**/test/wasm/**'\n";
		const reordered = mutate(
			mutate(TEST_WORKFLOW, nodeBeforeUnitTests, "      - name: Unit tests\n"),
			suiteRunTail,
			suiteRunTail + nodeBlock,
		);
		expect(
			fullSuitePlacementFailures(testSteps(reordered), "Unit tests"),
		).toEqual([
			"Unit tests: setup-node must sit immediately before Unit tests",
		]);

		// Causal version control: drift the Node pin.
		const wrongVersion = mutate(
			TEST_WORKFLOW,
			nodeBeforeUnitTests,
			nodeBlock.replace(`"${NODE_VERSION}"`, '"22.23.1"') +
				"      - name: Unit tests\n",
		);
		expect(
			fullSuitePlacementFailures(testSteps(wrongVersion), "Unit tests"),
		).toEqual([
			`Unit tests: setup-node must pin exactly node-version ${NODE_VERSION}`,
		]);

		// Causal action control: change the pinned commit.
		const wrongAction = mutate(
			TEST_WORKFLOW,
			nodeBeforeUnitTests,
			nodeBlock.replace(
				NODE_PIN,
				"actions/setup-node@0000000000000000000000000000000000000000",
			) + "      - name: Unit tests\n",
		);
		expect(
			fullSuitePlacementFailures(testSteps(wrongAction), "Unit tests"),
		).toEqual(["Unit tests: pinned setup-node step missing"]);

		// Causal condition control: re-gate the Node step to Linux.
		const conditional = mutate(
			TEST_WORKFLOW,
			nodeBeforeUnitTests,
			nodeBlock.replace(
				"        with:",
				"        if: runner.os == 'Linux'\n        with:",
			) + "      - name: Unit tests\n",
		);
		expect(
			fullSuitePlacementFailures(testSteps(conditional), "Unit tests"),
		).toEqual(["Unit tests: setup-node must run unconditionally"]);

		// Causal diagnostics control: drop the step-local lifecycle env.
		const minBunSuite =
			"      - name: Full package suite on the minimum supported Bun\n        timeout-minutes: 10\n        env:\n";
		const noEnv = mutate(
			TEST_WORKFLOW,
			minBunSuite + `          ${LIFECYCLE_ENV}: "1"\n`,
			minBunSuite,
		);
		expect(
			fullSuitePlacementFailures(
				wasmSteps(noEnv),
				wasmTarget.suite,
				wasmTarget.anchor,
			),
		).toEqual([
			`${wasmTarget.suite}: ${LIFECYCLE_ENV} must be set step-locally`,
		]);

		// Causal adjacency control: wedge a step between the Bun floor setup and the suite.
		const adjacented = mutate(
			TEST_WORKFLOW,
			"      - name: Full package suite on the minimum supported Bun\n",
			"      - name: Adjacency probe\n        run: true\n      - name: Full package suite on the minimum supported Bun\n",
		);
		expect(
			fullSuitePlacementFailures(
				wasmSteps(adjacented),
				wasmTarget.suite,
				wasmTarget.anchor,
			),
		).toEqual([
			`${wasmTarget.suite}: suite must stay directly after ${wasmTarget.anchor}`,
		]);

		// Causal control on the coverage lane as well.
		const noCoverageEnv = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "coverage.yml"),
			"utf8",
		).replace(
			`        env:\n          ${LIFECYCLE_ENV}: "1"\n`,
			"        env:\n",
		);
		expect(
			fullSuitePlacementFailures(
				parseWorkflow(noCoverageEnv).jobs?.coverage?.steps ?? [],
				"Bun coverage",
			),
		).toEqual([`Bun coverage: ${LIFECYCLE_ENV} must be set step-locally`]);
	});

	it("caps each PR runner job at ten minutes including reusable prebuilds", () => {
		for (const file of [
			"test",
			"coverage",
			"mutations",
			"codeql",
			"trivy",
			"build-prebuilds",
		]) {
			const jobs = workflow(`${file}.yml`).jobs ?? {};
			expect(Object.keys(jobs).length).toBeGreaterThan(0);
			for (const [name, job] of Object.entries(jobs)) {
				if (file === "test" && name === "linux-glibc-floor-build") continue;
				const limit = (job as Record<string, unknown>)["timeout-minutes"];
				const capped =
					typeof limit === "number"
						? Number.isInteger(limit) && limit >= 1 && limit <= 10
						: /^\$\{\{ github\.event_name == 'pull_request' && 10 \|\| [1-9]\d* \}\}$/.test(
								String(limit),
							);
				expect(capped, `${file}/${name}: ${limit}`).toBe(true);
			}
		}
	});

	it("runs the tooling and release gate tests on Linux", () => {
		const steps = parseWorkflow(TEST_WORKFLOW).jobs?.test?.steps ?? [];
		expect(steps).toContainEqual({
			name: "Tooling and release gate unit tests",
			if: "runner.os == 'Linux'",
			run: "bun test scripts/ tools/load/ tools/bench/ tools/fuzz/ tools/interop/tests/*.test.ts",
		});
	});

	it("tests integration pushes, exact tags, manual dispatches and pull requests", () => {
		for (const name of ["test.yml", "coverage.yml"]) {
			const triggers = workflow(name).on;
			expect(triggers?.push).toEqual({
				branches: ["main", "development"],
				tags: ["**"],
			});
			expect(triggers).toHaveProperty("workflow_dispatch");
			expect(triggers).toHaveProperty("pull_request");
		}
	});

	it("runs the entire package suite on the declared minimum with both WASM builds required", () => {
		const floor = "1.5.0";
		expect(WEBTRANSPORT_PACKAGE_JSON.engines?.bun).toBe(">=1.5.0 <1.6.0");
		expect(RELEASE_TOOLCHAIN.bun).toEqual([floor]);
		const steps = parseWorkflow(TEST_WORKFLOW).jobs?.wasm?.steps ?? [];
		const setup = steps.findIndex(
			(step) =>
				step.name === "Set up the minimum supported Bun" &&
				String(step.uses).startsWith("oven-sh/setup-bun@") &&
				(step.with as Record<string, unknown>)["bun-version"] === floor,
		);
		expect(setup).toBeGreaterThan(0);
		const before = steps
			.slice(0, setup)
			.flatMap((step) => String(step.run ?? "").split(/\n|&&/))
			.map((command) => command.trim());
		for (const build of [
			"bun run build:native",
			"bun run build:wasm",
			"bun run build:wasm:dist",
			"cargo build -p adversary",
		])
			expect(before).toContain(build);
		const suite = steps[setup + 1];
		expect(suite?.env).toMatchObject({
			WEBTRANSPORT_REQUIRE_WASM: "1",
			WEBTRANSPORT_REQUIRE_WASM_DIST: "1",
		});
		expect(String(suite?.run).trim().split("\n")).toEqual([
			"bun install --frozen-lockfile",
			"bun scripts/test-parallel.ts packages",
		]);
	});

	it("uses the same CodeQL actions and source policy on integration branches and tags", () => {
		const regular = workflow("codeql.yml").jobs?.analyze;
		const tagged = parseWorkflow(RELEASE_WORKFLOW).jobs?.codeql;
		expect(regular?.strategy?.matrix?.language).toEqual([
			"javascript-typescript",
			"rust",
		]);
		expect(tagged?.strategy?.matrix).toEqual(regular?.strategy?.matrix);
		const codeql = (steps: Array<Record<string, unknown>> = []) =>
			steps
				.filter((step) => String(step.uses).startsWith("github/codeql-action/"))
				.map(({ uses, with: options }) => ({ uses, options }));
		const extraction = workflow("codeql.yml").jobs?.["rust-database"];
		expect(extraction).toEqual(
			parseWorkflow(RELEASE_WORKFLOW).jobs?.["rust-database"],
		);
		expect(
			extraction?.steps?.some(
				(step) => step.run === "bash scripts/codeql-transfer.sh pack",
			),
		).toBe(true);
		for (const job of [regular, tagged, extraction]) {
			expect(job).not.toHaveProperty("if");
			expect(job).not.toHaveProperty("continue-on-error");
			for (const step of job?.steps ?? [])
				expect(step).not.toHaveProperty("continue-on-error");
		}
		const steps = codeql(regular?.steps);
		expect(codeql(tagged?.steps)).toEqual(steps);
		expect(steps).toHaveLength(2);
		expect(steps[0]?.options).toMatchObject({
			"build-mode": "none",
			"config-file": "./.github/codeql/codeql-config.yml",
		});
		expect(steps[1]?.options).toEqual({
			category: `/language:${gh("matrix.language")}`,
			output: `${gh("runner.temp")}/codeql-results`,
		});
		for (const job of [regular, tagged]) {
			expect(job?.env).toMatchObject({
				CODEQL_ACTION_DIFF_INFORMED_QUERIES: "false",
				CODEQL_OVERLAY_DATABASE_MODE: "none",
			});
			const ordered = job?.steps ?? [];
			const analyze = ordered.findIndex(
				(step) =>
					step.id === "analyze" &&
					String(step.uses).startsWith("github/codeql-action/analyze@"),
			);
			const gate = ordered.findIndex((step) =>
				String(step.run)
					.trim()
					.split("\n")
					.map((command) => command.trim())
					.includes(
						'python3 scripts/check-codeql-results.py "$SARIF_DIRECTORY" "$CODEQL_LANGUAGE"',
					),
			);
			expect(job).toHaveProperty("needs", "rust-database");
			const restore = ordered.findIndex(
				(step) => step.run === "bash scripts/codeql-transfer.sh restore",
			);
			expect(restore).toBeGreaterThan(0);
			expect(ordered[restore]?.if).toBe("matrix.language == 'rust'");
			expect(ordered[restore - 1]?.with).toHaveProperty(
				"artifact-ids",
				gh("needs.rust-database.outputs.artifact"),
			);
			expect(ordered[analyze]).not.toHaveProperty("if");
			expect(analyze).toBeGreaterThan(restore);
			expect(gate).toBeGreaterThan(analyze);
			expect(ordered[gate]?.env).toEqual({
				CODEQL_LANGUAGE: gh("matrix.language"),
				SARIF_DIRECTORY: gh("steps.analyze.outputs.sarif-output"),
			});
			expect(ordered[gate]).not.toHaveProperty("continue-on-error");
			expect(ordered[gate]).not.toHaveProperty("if");
		}
		const config = Bun.YAML.parse(
			readFileSync(
				join(PROJECT_ROOT, ".github", "codeql", "codeql-config.yml"),
				"utf8",
			),
		);
		expect(config).not.toHaveProperty("paths-ignore");
		expect(config).not.toHaveProperty("paths");
	});

	it("validates the IWA candidate before checkout and uses locked bundle tools", () => {
		const steps = workflow("iwa.yml").jobs?.["iwa-interop"]?.steps ?? [];
		const validate = steps[0];
		const head = "12".repeat(20);
		expect(validate?.env).toEqual({
			REQUESTED_COMMIT: gh("inputs.candidate_commit"),
		});
		for (const [requested, status] of [
			["", 0],
			[head, 0],
			["34".repeat(20), 1],
			["main", 1],
		] as const) {
			const result = spawnSync("bash", ["-ec", String(validate?.run)], {
				env: { ...process.env, REQUESTED_COMMIT: requested, GITHUB_SHA: head },
				timeout: 5000,
			});
			expect(result.status, requested).toBe(status);
		}
		expect(String(steps[1]?.uses)).toStartWith("actions/checkout@");
		expect(steps[1]?.with).toEqual({
			ref: gh("github.sha"),
			"persist-credentials": false,
		});
		expect(
			steps.find((step) => step["working-directory"] === "tools/iwa")?.run,
		).toBe("bun install --frozen-lockfile --ignore-scripts");
		const pack = String(steps.find((step) => step.name === "Package IWA")?.run);
		expect(pack).toContain("tools/iwa/node_modules/.bin/wbn ");
		expect(pack).toContain('require("./tools/iwa/node_modules/wbn-sign")');
		const manifest = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "tools", "iwa", "package.json"), "utf8"),
		);
		expect(manifest.dependencies).toEqual({
			wbn: RELEASE_TOOLCHAIN.wbn[0],
			"wbn-sign": RELEASE_TOOLCHAIN.wbnSign[0],
		});
		expect(existsSync(join(PROJECT_ROOT, "tools", "iwa", "bun.lock"))).toBe(
			true,
		);
	});
});

const DIAGNOSTIC_JOB = "scale-activation-diagnostics";
const DIAGNOSTIC_IF =
	"github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/codex/ga-browser'";
const DIAGNOSTIC_ENV = "LOAD_JOIN_DIAGNOSTICS";
const CAMPAIGN_COMMAND = "bun tools/load/distributed-scale.ts";
const DIAGNOSTIC_RUN_ENV = "WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN";
const DIAGNOSTIC_ADDON = "crates/native/webtransport-native.linux-x64-gnu.node";
const DIAGNOSTIC_CLIENT = "target/release/load-client";
const DIAGNOSTIC_REPORT =
	".release-evidence/load/distributed-scale-artifact.json";
const DIAGNOSTIC_DIR = "activation-diagnostics";
const DIAGNOSTIC_CAMPAIGN_STEP =
	"Distributed scale campaign (activation diagnostics)";
const DIAGNOSTIC_IDENTITY_STEP = "Record source, binary and compiler identity";
const DIAGNOSTIC_RECORD_STEP = "Record campaign binary and evidence copies";
const HOST_COUNTERS_SCRIPT = "tools/load/host-counters.py";
const HOST_COUNTERS_BEFORE_STEP = "Capture host counter baseline";
const HOST_COUNTERS_AFTER_STEP = "Capture host counter totals";
const HOST_COUNTERS_BEFORE_FILE = `${DIAGNOSTIC_DIR}/host-counters-before.json`;
const HOST_COUNTERS_AFTER_FILE = `${DIAGNOSTIC_DIR}/host-counters-totals.json`;
const PROCFS_OBSERVER_SCRIPT = "tools/load/procfs-observer.py";
const PROCFS_OBSERVER_FILE = `${DIAGNOSTIC_DIR}/procfs-observer.jsonl`;

function toolchainSetup(job: Record<string, unknown> | undefined) {
	const step = (job?.steps as ParsedSteps | undefined)?.find((entry) =>
		String(entry.uses).startsWith("dtolnay/rust-toolchain@"),
	);
	return step === undefined ? undefined : { uses: step.uses, with: step.with };
}

/** The guard, isolation, evidence-path and setup-parity contract of the
 * temporary scale-activation diagnostic job. Returns violations; an empty
 * list means the parsed job is compliant. */
function scaleActivationFailures(
	job: Record<string, unknown> | undefined,
	releaseScale: Record<string, unknown> | undefined,
): string[] {
	const failures: string[] = [];
	const scope = "scale activation:";
	if (job === undefined) return [`${scope} diagnostic job missing`];
	if (job.if !== DIAGNOSTIC_IF)
		failures.push(`${scope} exact workflow_dispatch ga-browser guard required`);
	if (job["runs-on"] !== "ubuntu-24.04")
		failures.push(`${scope} ubuntu-24.04 runner required`);
	if (job["timeout-minutes"] !== 10)
		failures.push(`${scope} ten-minute cap required`);
	if (
		JSON.stringify(job.permissions ?? null) !==
		JSON.stringify({ contents: "read" })
	)
		failures.push(`${scope} contents read permission only`);
	for (const key of ["needs", "outputs"])
		if (job[key] !== undefined)
			failures.push(`${scope} ${key} must stay absent`);
	if (
		JSON.stringify(job.env ?? null) !==
		JSON.stringify({ [DIAGNOSTIC_RUN_ENV]: "1" })
	)
		failures.push(
			`${scope} job env must match the release distributed-scale job`,
		);
	const steps = (job.steps ?? []) as ParsedSteps;
	const checkout = steps.find((step) =>
		String(step.uses).startsWith("actions/checkout@"),
	);
	if (
		checkout === undefined ||
		!String(checkout.uses).startsWith(
			"actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
		)
	)
		failures.push(`${scope} pinned checkout step missing`);
	else if (
		JSON.stringify(checkout.with ?? null) !==
		JSON.stringify({ ref: gh("github.sha"), "persist-credentials": false })
	)
		failures.push(`${scope} checkout must pin github.sha without credentials`);
	const toolchain = toolchainSetup(job);
	if (
		toolchain === undefined ||
		JSON.stringify(toolchain) !== JSON.stringify(toolchainSetup(releaseScale))
	)
		failures.push(
			`${scope} Rust toolchain setup must equal the release distributed-scale job`,
		);
	const campaign = steps.find((step) => step.name === DIAGNOSTIC_CAMPAIGN_STEP);
	if (campaign === undefined) failures.push(`${scope} campaign step missing`);
	else {
		const runLines = String(campaign.run)
			.split("\n")
			.map((line) => line.trim())
			.filter((line) => line.length > 0);
		const campaignLine = `${CAMPAIGN_COMMAND} || campaign_status=$?`;
		if (!runLines.includes(campaignLine))
			failures.push(`${scope} campaign command must stay unchanged`);
		if (
			runLines[runLines.length - 1] !== 'exit "$campaign_status"' ||
			runLines[0] !== "campaign_status=0"
		)
			failures.push(
				`${scope} campaign exit status must be preserved explicitly`,
			);
		const guards = runLines.filter((line) => line.includes("$OBSERVE_SCALE"));
		if (
			guards.length !== 2 ||
			!guards.every(
				(line) => line === 'if [ "$OBSERVE_SCALE" = "true" ]; then',
			) ||
			runLines.some((line) => line.includes("${{"))
		)
			failures.push(
				`${scope} observer launch must be gated on the observe_scale input`,
			);
		const launches = runLines.filter((line) =>
			line.includes(PROCFS_OBSERVER_SCRIPT),
		);
		const singleLaunch = launches.length === 1 ? launches[0] : undefined;
		const launch =
			singleLaunch !== undefined && singleLaunch.endsWith("&")
				? singleLaunch
				: "";
		if (launch === "")
			failures.push(
				`${scope} exactly one backgrounded procfs observer launch required`,
			);
		else {
			if (
				!launch.startsWith(
					`timeout --kill-after=1s 149s python3 ${PROCFS_OBSERVER_SCRIPT} `,
				)
			)
				failures.push(
					`${scope} observer must be bounded by an observer-only timeout`,
				);
			if (!launch.includes(`--out ${PROCFS_OBSERVER_FILE}`))
				failures.push(
					`${scope} observer output must stay in the visible diagnostic dir`,
				);
			if (!launch.includes("--parent-pid $$"))
				failures.push(`${scope} observer must bind to the campaign shell pid`);
			if (!launch.includes('--stop-file "$observer_stop"'))
				failures.push(
					`${scope} observer must stop cooperatively via the stop file`,
				);
		}
		const campaignIndex = runLines.indexOf(campaignLine);
		const launchIndex = runLines.indexOf(launch);
		if (launch !== "" && campaignIndex >= 0 && launchIndex >= campaignIndex)
			failures.push(
				`${scope} observer must launch directly before the campaign command`,
			);
		const beforeCampaign = runLines.slice(0, campaignIndex);
		if (
			campaignIndex >= 0 &&
			beforeCampaign.some((line) =>
				/(^|[;&|]\s*)(wait|sleep)(\s|$|;)/.test(line),
			)
		)
			failures.push(`${scope} observer must not delay the campaign start`);
		const afterCampaign = runLines.slice(campaignIndex + 1);
		if (
			(campaignIndex >= 0 &&
				!afterCampaign.includes('touch "$observer_stop"')) ||
			!afterCampaign.includes('kill -0 "$observer_pid" 2>/dev/null || break') ||
			!afterCampaign.includes("sleep 0.5") ||
			!afterCampaign.some((line) => line.startsWith("for _ in 1 2 3 4 5 6 7 8"))
		)
			failures.push(
				`${scope} observer cleanup must stay bounded after the campaign`,
			);
		const trap = runLines.find((line) => line.startsWith("trap "));
		if (
			trap !== undefined &&
			(trap.includes("kill") || trap !== `trap 'touch "$observer_stop"' EXIT`)
		)
			failures.push(
				`${scope} campaign exit needs an EXIT trap that only requests the observer stop`,
			);
		if (
			JSON.stringify(campaign.env ?? null) !==
			JSON.stringify({
				[DIAGNOSTIC_ENV]: "1",
				OBSERVE_SCALE: "${{ inputs.observe_scale }}",
			})
		)
			failures.push(
				`${scope} ${DIAGNOSTIC_ENV} must be set only on the campaign step`,
			);
		const selfTests = steps.filter((step) =>
			String(step.name ?? "").includes("observer self-tests"),
		);
		const uploadIndex = steps.findIndex((step) =>
			String(step.name ?? "").includes("Upload scale activation diagnostics"),
		);
		const selfTest = selfTests.length === 1 ? selfTests[0] : undefined;
		if (
			selfTest === undefined ||
			selfTest.if !== "always()" ||
			selfTest["timeout-minutes"] !== 5 ||
			steps.indexOf(selfTest) <= uploadIndex ||
			!String(selfTest.run).startsWith("timeout 60 python3") ||
			!String(selfTest.run).includes(
				"python3 tools/load/host-counters.py --self-test",
			) ||
			!String(selfTest.run).includes(
				"timeout 240 python3 tools/load/procfs-observer-selftest.py",
			)
		)
			failures.push(
				`${scope} observer self-tests must run bounded with always() after upload`,
			);
		if (campaign["continue-on-error"] !== undefined)
			failures.push(`${scope} campaign failure must fail the job`);
		if (campaign.if !== undefined)
			failures.push(`${scope} campaign step must run unconditionally`);
	}
	for (const step of steps)
		if (
			step !== campaign &&
			(step.env as Record<string, unknown> | undefined)?.[DIAGNOSTIC_ENV] !==
				undefined
		)
			failures.push(
				`${scope} ${DIAGNOSTIC_ENV} must stay off every other step`,
			);
	const identity = steps.find((step) => step.name === DIAGNOSTIC_IDENTITY_STEP);
	if (
		identity === undefined ||
		!String(identity.run).includes(DIAGNOSTIC_ADDON) ||
		!String(identity.run).includes("rustc --version")
	)
		failures.push(
			`${scope} identity step must hash the real build output and record the compiler`,
		);
	const record = steps.find((step) => step.name === DIAGNOSTIC_RECORD_STEP);
	if (record === undefined || record.if !== "always()")
		failures.push(`${scope} campaign evidence copy step must run always()`);
	else {
		const run = String(record.run);
		if (!run.includes(`sha256sum ${DIAGNOSTIC_CLIENT}`))
			failures.push(`${scope} campaign binary must be hashed and required`);
		if (
			!run.includes(
				`cp ${DIAGNOSTIC_REPORT} ${DIAGNOSTIC_DIR}/distributed-scale-artifact.json`,
			)
		)
			failures.push(
				`${scope} campaign report must be copied to the visible diagnostic dir`,
			);
	}
	const campaignIndex = steps.findIndex(
		(step) => step.name === DIAGNOSTIC_CAMPAIGN_STEP,
	);
	const countersBefore = steps.find(
		(step) => step.name === HOST_COUNTERS_BEFORE_STEP,
	);
	if (countersBefore === undefined)
		failures.push(`${scope} host counter baseline step missing`);
	else {
		const run = String(countersBefore.run);
		if (!run.includes(`timeout 30 python3 ${HOST_COUNTERS_SCRIPT}`))
			failures.push(
				`${scope} host counter baseline must stay bounded via the host counters script`,
			);
		if (!run.includes(HOST_COUNTERS_BEFORE_FILE))
			failures.push(`${scope} host counter baseline file missing`);
		if (countersBefore["continue-on-error"] !== true)
			failures.push(
				`${scope} host counter baseline must stay continue-on-error to preserve the campaign exit`,
			);
		if (run.includes(".release-evidence"))
			failures.push(`${scope} host counters must stay out of release evidence`);
		if (campaignIndex >= 0 && steps.indexOf(countersBefore) >= campaignIndex)
			failures.push(`${scope} host counter baseline must precede the campaign`);
	}
	const countersAfter = steps.find(
		(step) => step.name === HOST_COUNTERS_AFTER_STEP,
	);
	if (countersAfter === undefined)
		failures.push(`${scope} host counter totals step missing`);
	else {
		if (countersAfter.if !== "always()")
			failures.push(`${scope} host counter totals must run always()`);
		if (countersAfter["continue-on-error"] !== true)
			failures.push(
				`${scope} host counter totals must stay continue-on-error to preserve the campaign exit`,
			);
		const run = String(countersAfter.run);
		if (!run.includes(`timeout 30 python3 ${HOST_COUNTERS_SCRIPT}`))
			failures.push(
				`${scope} host counter totals must stay bounded via the host counters script`,
			);
		if (
			!run.includes(HOST_COUNTERS_AFTER_FILE) ||
			!run.includes(HOST_COUNTERS_BEFORE_FILE)
		)
			failures.push(`${scope} host counter totals must diff the baseline file`);
		if (campaignIndex >= 0 && steps.indexOf(countersAfter) <= campaignIndex)
			failures.push(`${scope} host counter totals must follow the campaign`);
	}
	const upload = steps.find((step) =>
		String(step.uses).startsWith("actions/upload-artifact@"),
	);
	if (upload === undefined || upload.if !== "always()")
		failures.push(`${scope} upload must run always()`);
	else {
		const options = upload.with as Record<string, unknown> | undefined;
		const paths = String(options?.path ?? "")
			.split("\n")
			.map((entry) => entry.trim())
			.filter((entry) => entry.length > 0);
		const requiredPaths = [
			`${DIAGNOSTIC_DIR}/identity.txt`,
			`${DIAGNOSTIC_DIR}/campaign-binary.txt`,
			HOST_COUNTERS_BEFORE_FILE,
			HOST_COUNTERS_AFTER_FILE,
			`${DIAGNOSTIC_DIR}/distributed-scale-artifact.json`,
			PROCFS_OBSERVER_FILE,
		];
		if (
			paths.length !== requiredPaths.length ||
			!paths.every(
				(entry) =>
					entry.startsWith(`${DIAGNOSTIC_DIR}/`) && !entry.includes("*"),
			) ||
			new Set(paths).size !== requiredPaths.length ||
			!requiredPaths.every((entry) => paths.includes(entry))
		)
			failures.push(
				`${scope} upload must list explicit visible diagnostic file names`,
			);
		if (options?.["if-no-files-found"] !== "error")
			failures.push(`${scope} upload must error on missing diagnostics`);
	}
	for (const step of steps)
		if (String(step.run ?? "").includes("--claim"))
			failures.push(`${scope} no release claim attachment allowed`);
	return failures;
}

describe("temporary scale activation diagnostic job", () => {
	const coverageText = readFileSync(
		join(PROJECT_ROOT, ".github", "workflows", "coverage.yml"),
		"utf8",
	);
	const coverage: ParsedWorkflowDoc = parseWorkflow(coverageText);
	const releaseScale = parseWorkflow(RELEASE_WORKFLOW).jobs?.[
		"distributed-scale"
	] as Record<string, unknown> | undefined;
	const diagnostic = coverage.jobs?.[DIAGNOSTIC_JOB] as
		| Record<string, unknown>
		| undefined;
	const scope = "scale activation:";

	it("keeps one dispatch-guarded diagnostic job outside every other trigger", () => {
		expect(Object.keys(coverage.jobs ?? {})).toEqual([
			"coverage",
			DIAGNOSTIC_JOB,
		]);
		expect(coverage.permissions).toEqual({});
		expect(Object.keys((coverage.on ?? {}) as object).sort()).toEqual([
			"pull_request",
			"push",
			"workflow_dispatch",
		]);
		const dispatch = (coverage.on as Record<string, unknown> | undefined)
			?.workflow_dispatch as Record<string, unknown> | undefined;
		expect(Object.keys((dispatch?.inputs ?? {}) as object)).toEqual([
			"observe_scale",
		]);
		expect(
			(dispatch?.inputs as Record<string, Record<string, unknown>> | undefined)
				?.observe_scale,
		).toEqual({
			description:
				"Attach the bounded procfs observer to the scale campaign (paired off/on runs)",
			required: false,
			type: "boolean",
			default: false,
		});
		expect(coverageText.split("\n    inputs:").length - 1).toBe(1);
		expect(scaleActivationFailures(diagnostic, releaseScale)).toEqual([]);
		expect(
			coverageText.split(DIAGNOSTIC_ENV).length - 1,
			"coverage.yml diagnostic env occurrences",
		).toBe(1);
	});

	it("pins the claims coverage producer to the current coverage workflow bytes", () => {
		const claims = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "docs", "release-claims.json"), "utf8"),
		) as { claims?: Array<Record<string, unknown>> };
		const gate = (claims.claims ?? []).find(
			(entry) => entry.id === "coverage-gates",
		);
		const producer = (
			(gate?.producers ?? []) as Array<Record<string, unknown>>
		).find((entry) => entry.workflow === ".github/workflows/coverage.yml");
		expect(producer?.workflowSha256).toBe(
			createHash("sha256").update(coverageText).digest("hex"),
		);
	});

	it("causally rejects guard drift, setup divergence, env leakage, missing diagnostics and claim attachment", () => {
		const mutate = (search: string, replacement: string) => {
			if (coverageText.split(search).length - 1 !== 1)
				throw new Error(`missing unique anchor: ${search.slice(0, 60)}`);
			return parseWorkflow(coverageText.replace(search, replacement)).jobs?.[
				DIAGNOSTIC_JOB
			] as Record<string, unknown> | undefined;
		};
		expect(
			scaleActivationFailures(
				mutate(
					"github.ref == 'refs/heads/codex/ga-browser'",
					"github.ref == 'refs/heads/main'",
				),
				releaseScale,
			),
		).toEqual([`${scope} exact workflow_dispatch ga-browser guard required`]);
		expect(
			scaleActivationFailures(
				mutate(
					"github.event_name == 'workflow_dispatch'",
					"github.event_name == 'push'",
				),
				releaseScale,
			),
		).toEqual([`${scope} exact workflow_dispatch ga-browser guard required`]);
		expect(
			scaleActivationFailures(
				mutate("persist-credentials: false", "persist-credentials: true"),
				releaseScale,
			),
		).toEqual([`${scope} checkout must pin github.sha without credentials`]);
		expect(
			scaleActivationFailures(
				mutate(
					"persist-credentials: false\n      - uses: dtolnay/rust-toolchain@4cda84d5c5c54efe2404f9d843567869ab1699d4 # stable action resolved 2026-07-21\n        with:\n          toolchain: 1.100.1\n",
					"persist-credentials: false\n      - uses: dtolnay/rust-toolchain@4cda84d5c5c54efe2404f9d843567869ab1699d4 # stable action resolved 2026-07-21\n        with:\n          toolchain: 1.100.0\n",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} Rust toolchain setup must equal the release distributed-scale job`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"    runs-on: ubuntu-24.04\n    timeout-minutes: 10\n",
					"    runs-on: ubuntu-24.04\n    timeout-minutes: 30\n",
				),
				releaseScale,
			),
		).toEqual([`${scope} ten-minute cap required`]);
		expect(
			scaleActivationFailures(
				mutate(
					'    timeout-minutes: 10\n    permissions:\n      contents: read\n    env:\n      WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1"\n',
					"    timeout-minutes: 10\n    permissions:\n      contents: read\n",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} job env must match the release distributed-scale job`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"          bun tools/load/distributed-scale.ts || campaign_status=$?\n",
					"          LOAD_JOIN_DIAGNOSTICS=1 bun tools/load/distributed-scale.ts || campaign_status=$?\n",
				),
				releaseScale,
			),
		).toEqual([`${scope} campaign command must stay unchanged`]);
		expect(
			scaleActivationFailures(
				mutate(
					'          LOAD_JOIN_DIAGNOSTICS: "1"\n',
					'          LOAD_JOIN_DIAGNOSTICS: "0"\n',
				),
				releaseScale,
			),
		).toEqual([
			`${scope} ${DIAGNOSTIC_ENV} must be set only on the campaign step`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					`      - name: ${DIAGNOSTIC_CAMPAIGN_STEP}\n`,
					`      - name: ${DIAGNOSTIC_CAMPAIGN_STEP}\n        continue-on-error: true\n`,
				),
				releaseScale,
			),
		).toEqual([`${scope} campaign failure must fail the job`]);
		expect(
			scaleActivationFailures(
				mutate(
					`          sha256sum ${DIAGNOSTIC_CLIENT} > ${DIAGNOSTIC_DIR}/campaign-binary.txt\n`,
					"",
				),
				releaseScale,
			),
		).toEqual([`${scope} campaign binary must be hashed and required`]);
		expect(
			scaleActivationFailures(
				mutate(
					`          cp ${DIAGNOSTIC_REPORT} ${DIAGNOSTIC_DIR}/distributed-scale-artifact.json\n`,
					"",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} campaign report must be copied to the visible diagnostic dir`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"      - name: Upload scale activation diagnostics\n        if: always()\n",
					"      - name: Upload scale activation diagnostics\n",
				),
				releaseScale,
			),
		).toEqual([`${scope} upload must run always()`]);
		expect(
			scaleActivationFailures(
				mutate(
					`            ${DIAGNOSTIC_DIR}/procfs-observer.jsonl\n          if-no-files-found: error\n`,
					`            ${DIAGNOSTIC_DIR}/procfs-observer.jsonl\n          if-no-files-found: ignore\n`,
				),
				releaseScale,
			),
		).toEqual([`${scope} upload must error on missing diagnostics`]);
		expect(
			scaleActivationFailures(
				mutate(
					`            ${DIAGNOSTIC_DIR}/identity.txt\n`,
					`            ${DIAGNOSTIC_DIR}/*.txt\n`,
				),
				releaseScale,
			),
		).toEqual([
			`${scope} upload must list explicit visible diagnostic file names`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"          bun tools/load/distributed-scale.ts || campaign_status=$?\n",
					"          bun tools/load/distributed-scale.ts --claim release-ga.json || campaign_status=$?\n",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} campaign command must stay unchanged`,
			`${scope} no release claim attachment allowed`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					'if [ "$OBSERVE_SCALE" = "true" ]; then\n            mkdir -p',
					"if true; then\n            mkdir -p",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} observer launch must be gated on the observe_scale input`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"timeout --kill-after=1s 149s python3 tools/load/procfs-observer.py",
					"python3 tools/load/procfs-observer.py",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} observer must be bounded by an observer-only timeout`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					"          bun tools/load/distributed-scale.ts || campaign_status=$?\n",
					"          sleep 30\n          bun tools/load/distributed-scale.ts || campaign_status=$?\n",
				),
				releaseScale,
			),
		).toEqual([`${scope} observer must not delay the campaign start`]);
		expect(
			scaleActivationFailures(
				mutate(
					"trap 'touch \"$observer_stop\"' EXIT",
					"trap 'kill \"$observer_pid\" 2>/dev/null || true' EXIT",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} campaign exit needs an EXIT trap that only requests the observer stop`,
		]);
		expect(
			scaleActivationFailures(
				mutate(' --stop-file "$observer_stop"', ""),
				releaseScale,
			),
		).toEqual([`${scope} observer must stop cooperatively via the stop file`]);
		expect(
			scaleActivationFailures(
				mutate(
					"timeout 240 python3 tools/load/procfs-observer-selftest.py",
					"timeout 240 python3 tools/load/absent-selftest.py",
				),
				releaseScale,
			),
		).toEqual([
			`${scope} observer self-tests must run bounded with always() after upload`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					'if [ "$OBSERVE_SCALE" = "true" ]; then\n            mkdir -p',
					'if [ "${{ inputs.observe_scale }}" = "true" ]; then\n            mkdir -p',
				),
				releaseScale,
			),
		).toEqual([
			`${scope} observer launch must be gated on the observe_scale input`,
		]);
		expect(
			scaleActivationFailures(
				mutate("\n          OBSERVE_SCALE: ${{ inputs.observe_scale }}", ""),
				releaseScale,
			),
		).toEqual([
			`${scope} ${DIAGNOSTIC_ENV} must be set only on the campaign step`,
		]);
		expect(
			scaleActivationFailures(
				mutate(
					'            touch "$observer_stop"\n            for _ in 1 2 3 4 5 6 7 8; do\n              kill -0 "$observer_pid" 2>/dev/null || break\n              sleep 0.5\n            done',
					'            touch "$observer_stop"\n            wait "$observer_pid"',
				),
				releaseScale,
			),
		).toEqual([
			`${scope} observer cleanup must stay bounded after the campaign`,
		]);
		expect(
			scaleActivationFailures(
				mutate('          exit "$campaign_status"\n', "          true\n"),
				releaseScale,
			),
		).toEqual([`${scope} campaign exit status must be preserved explicitly`]);
		const baselineStepYaml = `      - name: ${HOST_COUNTERS_BEFORE_STEP}\n        continue-on-error: true\n        run: |\n          mkdir -p activation-diagnostics\n          timeout 30 python3 ${HOST_COUNTERS_SCRIPT} ${HOST_COUNTERS_BEFORE_FILE}\n`;
		const totalsStepYaml = `      - name: ${HOST_COUNTERS_AFTER_STEP}\n        if: always()\n        continue-on-error: true\n        run: |\n          mkdir -p activation-diagnostics\n          timeout 30 python3 ${HOST_COUNTERS_SCRIPT} --baseline ${HOST_COUNTERS_BEFORE_FILE} ${HOST_COUNTERS_AFTER_FILE}\n`;
		expect(
			scaleActivationFailures(mutate(baselineStepYaml, ""), releaseScale),
		).toEqual([`${scope} host counter baseline step missing`]);
		expect(
			scaleActivationFailures(mutate(totalsStepYaml, ""), releaseScale),
		).toEqual([`${scope} host counter totals step missing`]);
		expect(
			scaleActivationFailures(
				mutate(
					`      - name: ${HOST_COUNTERS_AFTER_STEP}\n        if: always()\n`,
					`      - name: ${HOST_COUNTERS_AFTER_STEP}\n`,
				),
				releaseScale,
			),
		).toEqual([`${scope} host counter totals must run always()`]);
		expect(
			scaleActivationFailures(
				mutate(
					`timeout 30 python3 ${HOST_COUNTERS_SCRIPT} ${HOST_COUNTERS_BEFORE_FILE}`,
					`python3 ${HOST_COUNTERS_SCRIPT} ${HOST_COUNTERS_BEFORE_FILE}`,
				),
				releaseScale,
			),
		).toEqual([
			`${scope} host counter baseline must stay bounded via the host counters script`,
		]);
		if (coverageText.split(baselineStepYaml).length - 1 !== 1)
			throw new Error("missing unique baseline anchor");
		const campaignRun = '          exit "$campaign_status"\n';
		const reordered = coverageText
			.replace(baselineStepYaml, "")
			.replace(campaignRun, campaignRun + baselineStepYaml);
		if (
			parseWorkflow(reordered).jobs?.[DIAGNOSTIC_JOB] === undefined ||
			reordered.split(campaignRun).length - 1 !== 1
		)
			throw new Error("missing unique campaign run anchor");
		expect(
			scaleActivationFailures(
				parseWorkflow(reordered).jobs?.[DIAGNOSTIC_JOB],
				releaseScale,
			),
		).toEqual([`${scope} host counter baseline must precede the campaign`]);
		expect(
			scaleActivationFailures(
				mutate(
					`        if: always()\n        continue-on-error: true\n        run: |\n          mkdir -p activation-diagnostics\n          timeout 30 python3 ${HOST_COUNTERS_SCRIPT} --baseline`,
					`        if: always()\n        run: |\n          mkdir -p activation-diagnostics\n          timeout 30 python3 ${HOST_COUNTERS_SCRIPT} --baseline`,
				),
				releaseScale,
			),
		).toEqual([
			`${scope} host counter totals must stay continue-on-error to preserve the campaign exit`,
		]);
		expect(
			scaleActivationFailures(
				mutate(`            ${HOST_COUNTERS_AFTER_FILE}\n`, ""),
				releaseScale,
			),
		).toEqual([
			`${scope} upload must list explicit visible diagnostic file names`,
		]);
	});
});

const COVERAGE_UNINSTRUMENTED_DIRS = [
	"target/release",
	"target/debug",
	"crates/wasm/target/release",
	"crates/wasm/target/debug",
];
const TARGET_GUARD_STEP = "Verify uninstrumented cargo target directories";

/** The cache-layout, target-dir guard, floor and command contract of the
 * coverage job itself (not the temporary diagnostic job). Returns
 * human-readable violations; empty means compliant. */
function coverageHygieneFailures(
	job: Record<string, unknown> | undefined,
): string[] {
	const scope = "coverage hygiene:";
	const steps = (job?.steps ?? []) as ParsedSteps;
	const failures: string[] = [];
	const cacheIndex = steps.findIndex((step) =>
		String(step.uses).startsWith("actions/cache@"),
	);
	const cache = cacheIndex < 0 ? undefined : steps[cacheIndex];
	if (cache === undefined) return [`${scope} cache step missing`];
	const options = cache.with as Record<string, unknown> | undefined;
	const paths = String(options?.path ?? "")
		.split("\n")
		.map((entry) => entry.trim())
		.filter((entry) => entry.length > 0);
	if (paths.includes("target") || paths.includes("crates/wasm/target"))
		failures.push(`${scope} cache must not include whole cargo target trees`);
	for (const dir of COVERAGE_UNINSTRUMENTED_DIRS)
		if (!paths.includes(dir))
			failures.push(`${scope} cache must include ${dir}`);
	const key = String(options?.key ?? "");
	if (!key.startsWith("cargo-coverage-") || !key.includes("-v2-"))
		failures.push(`${scope} cache key must be rotated to v2`);
	if ("restore-keys" in (options ?? {}))
		failures.push(`${scope} cache must not restore older keys as fallback`);
	const guardIndexes = steps
		.map((step, index) => [step.name === TARGET_GUARD_STEP, index] as const)
		.filter(([match]) => match)
		.map(([, index]) => index);
	const guardIndex = guardIndexes.length === 1 ? guardIndexes[0] : undefined;
	if (guardIndex === undefined)
		failures.push(`${scope} target guard step required exactly once`);
	else {
		const guardStep = steps[guardIndex];
		const runLines = String(guardStep?.run ?? "")
			.split("\n")
			.map((line) => line.trim())
			.filter((line) => line.length > 0);
		if (
			JSON.stringify(runLines) !==
			JSON.stringify([
				"python3 scripts/coverage-target-guard.py --self-test",
				"python3 scripts/coverage-target-guard.py",
			])
		)
			failures.push(
				`${scope} guard must run its self-test and then itself as exactly two commands`,
			);
		if (
			guardStep?.if !== undefined ||
			guardStep?.["continue-on-error"] !== undefined
		)
			failures.push(
				`${scope} guard step must run unconditionally and fail the job`,
			);
		const firstCoverageCommand = steps.findIndex((step) =>
			String(step.run ?? "").includes("cargo llvm-cov"),
		);
		if (!(cacheIndex < guardIndex && guardIndex < firstCoverageCommand))
			failures.push(
				`${scope} target guard must run after cache restore and before coverage commands`,
			);
	}
	const floor = steps.find(
		(step) => step.name === "Enforce risk-module coverage floors",
	);
	if (floor === undefined) failures.push(`${scope} floor step required`);
	else {
		const run = String(floor.run);
		for (const entry of [
			'"crates/native/src/limits.rs": (90.0, 90.0, 80.0),',
			'"crates/wasm/src/governor.rs": (90.0, 90.0, 80.0),',
			'"packages/webtransport/src/wasm/api.ts": (90.0, 90.0, None),',
		])
			if (!run.includes(entry))
				failures.push(
					`${scope} coverage floors must stay unchanged (${entry})`,
				);
	}
	const native = steps.find((step) => step.name === "Native coverage");
	if (
		String(native?.run) !==
		"cargo llvm-cov --workspace --branch --json --output-path coverage/native-coverage.json"
	)
		failures.push(`${scope} native coverage command must stay unchanged`);
	const wasm = steps.find((step) => step.name === "WASM coverage");
	if (
		String(wasm?.run) !==
		"cargo llvm-cov --manifest-path crates/wasm/Cargo.toml --branch --json --output-path coverage/wasm-coverage.json"
	)
		failures.push(`${scope} wasm coverage command must stay unchanged`);
	const upload = steps.find((step) =>
		String(step.uses).startsWith("actions/upload-artifact@"),
	);
	if (upload?.if !== "always()")
		failures.push(`${scope} raw coverage reports must upload even on failure`);
	return failures;
}

describe("coverage job instrumentation hygiene", () => {
	const coverageText = readFileSync(
		join(PROJECT_ROOT, ".github", "workflows", "coverage.yml"),
		"utf8",
	);
	const coverage: ParsedWorkflowDoc = parseWorkflow(coverageText);

	it("caches only uninstrumented dirs, guards after restore and keeps floors, commands and failure-path uploads", () => {
		expect(coverageHygieneFailures(coverage.jobs?.coverage)).toEqual([]);
		expect(coverageText.split(TARGET_GUARD_STEP).length - 1).toBe(1);
	});

	it("causally rejects whole-target caches, fallback restores, key regression, guard drift, floor drift and lost failure uploads", () => {
		const mutate = (search: string, replacement: string) => {
			if (coverageText.split(search).length - 1 !== 1)
				throw new Error(`missing unique anchor: ${search.slice(0, 60)}`);
			return parseWorkflow(coverageText.replace(search, replacement)).jobs
				?.coverage as Record<string, unknown> | undefined;
		};
		expect(
			coverageHygieneFailures(
				mutate(
					"            crates/wasm/target/release\n            crates/wasm/target/debug\n",
					"            crates/wasm/target\n",
				),
			),
		).toEqual([
			"coverage hygiene: cache must not include whole cargo target trees",
			"coverage hygiene: cache must include crates/wasm/target/release",
			"coverage hygiene: cache must include crates/wasm/target/debug",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					"          key: cargo-coverage-",
					"          restore-keys: |\n            cargo-coverage-${{ runner.os }}-\n          key: cargo-coverage-",
				),
			),
		).toEqual([
			"coverage hygiene: cache must not restore older keys as fallback",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					"cargo-coverage-${{ runner.os }}-v2-",
					"cargo-coverage-${{ runner.os }}-",
				),
			),
		).toEqual(["coverage hygiene: cache key must be rotated to v2"]);
		expect(
			coverageHygieneFailures(
				mutate(
					`      - name: ${TARGET_GUARD_STEP}\n`,
					"      - name: Deferred target check\n",
				),
			),
		).toEqual(["coverage hygiene: target guard step required exactly once"]);
		expect(
			coverageHygieneFailures(
				mutate(
					"          python3 scripts/coverage-target-guard.py --self-test\n",
					"",
				),
			),
		).toEqual([
			"coverage hygiene: guard must run its self-test and then itself as exactly two commands",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					"          python3 scripts/coverage-target-guard.py --self-test\n          python3 scripts/coverage-target-guard.py\n",
					"          python3 scripts/coverage-target-guard.py --self-test\n",
				),
			),
		).toEqual([
			"coverage hygiene: guard must run its self-test and then itself as exactly two commands",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					`      - name: ${TARGET_GUARD_STEP}\n`,
					`      - name: ${TARGET_GUARD_STEP}\n        if: github.event_name == 'pull_request'\n`,
				),
			),
		).toEqual([
			"coverage hygiene: guard step must run unconditionally and fail the job",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					`      - name: ${TARGET_GUARD_STEP}\n`,
					`      - name: ${TARGET_GUARD_STEP}\n        continue-on-error: true\n`,
				),
			),
		).toEqual([
			"coverage hygiene: guard step must run unconditionally and fail the job",
		]);
		const guardBlock = `      - name: ${TARGET_GUARD_STEP}\n        # Runs after cache restore and before any coverage command. Refuses\n        # CARGO_LLVM_COV_TARGET_DIR/CARGO_TARGET_DIR redirection, symlinked\n        # cargo target paths, any target_directory drift per cargo metadata\n        # --locked, and a preexisting llvm-cov-target (even dangling) from a\n        # restored cache. It never deletes evidence: a refusal keeps the exact\n        # restored bytes for inspection. The self-test first proves the guard\n        # against clean, contaminated, symlinked and redirected layouts.\n        run: |\n          python3 scripts/coverage-target-guard.py --self-test\n          python3 scripts/coverage-target-guard.py\n`;
		if (coverageText.split(guardBlock).length - 1 !== 1)
			throw new Error("missing unique guard step block");
		expect(
			coverageHygieneFailures(
				parseWorkflow(
					coverageText
						.replace(guardBlock, "")
						.replace(
							"      - name: Native coverage\n",
							guardBlock + "      - name: Native coverage\n",
						),
				).jobs?.coverage as Record<string, unknown> | undefined,
			),
		).toEqual([
			"coverage hygiene: target guard must run after cache restore and before coverage commands",
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					'"crates/wasm/src/governor.rs": (90.0, 90.0, 80.0),',
					'"crates/wasm/src/governor.rs": (85.0, 90.0, 80.0),',
				),
			),
		).toEqual([
			'coverage hygiene: coverage floors must stay unchanged ("crates/wasm/src/governor.rs": (90.0, 90.0, 80.0),)',
		]);
		expect(
			coverageHygieneFailures(
				mutate(
					"cargo llvm-cov --manifest-path crates/wasm/Cargo.toml --branch --json",
					"cargo llvm-cov --manifest-path crates/wasm/Cargo.toml --branch --summary-only --json",
				),
			),
		).toEqual(["coverage hygiene: wasm coverage command must stay unchanged"]);
		expect(
			coverageHygieneFailures(
				mutate(
					"      - name: Upload coverage artifacts\n        if: always()\n",
					"      - name: Upload coverage artifacts\n",
				),
			),
		).toEqual([
			"coverage hygiene: raw coverage reports must upload even on failure",
		]);
	});
});
