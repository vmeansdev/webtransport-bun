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
