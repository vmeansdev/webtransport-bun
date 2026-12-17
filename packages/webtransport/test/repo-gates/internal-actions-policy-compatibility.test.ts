import { describe, expect, it } from "bun:test";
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
		const floor =
			WEBTRANSPORT_PACKAGE_JSON.engines?.bun?.replace(/^>=/, "") ?? "";
		expect(RELEASE_TOOLCHAIN.bun).toContain(floor);
		const steps = parseWorkflow(TEST_WORKFLOW).jobs?.wasm?.steps ?? [];
		const setup = steps.findIndex(
			(step) =>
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
