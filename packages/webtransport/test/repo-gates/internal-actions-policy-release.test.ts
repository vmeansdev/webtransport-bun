import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	realpathSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import {
	bindReleaseToolchain,
	canonicalPathKey,
	normalizePathEnv,
} from "../../../../scripts/rust-toolchain-bind.ts";
import {
	executionManifest,
	targets,
} from "../../../../scripts/test-execution.ts";
import {
	createPolicyRunner,
	LOCAL_CI_SCRIPT,
	mutatePublishWorkflow,
	NATIVE_BUILD_SCRIPT,
	PIN,
	PROJECT_ROOT,
	PUBLISH_WORKFLOW,
	parseWorkflow,
	RELEASE_TOOLCHAIN,
	RELEASE_WORKFLOW,
	ROOT_PACKAGE_JSON,
	SUPPLY_CHAIN_WORKFLOW,
	TEST_WORKFLOW,
	WEBTRANSPORT_PACKAGE_JSON,
} from "../helpers/actions-policy-setup";

setDefaultTimeout(30_000);

const { runPolicy, cleanup } = createPolicyRunner();
afterEach(cleanup);

function commands(script: unknown) {
	return String(script)
		.split("\n")
		.map((line) => line.trim())
		.filter((line) => line && !line.startsWith("#"));
}

function requiredStep(
	steps: Record<string, unknown>[],
	matches: (step: Record<string, unknown>) => boolean,
	expectedIf?: string,
) {
	const index = steps.findIndex(matches);
	expect(index).toBeGreaterThanOrEqual(0);
	if (expectedIf === undefined) {
		expect(steps[index]).not.toHaveProperty("if");
	} else {
		expect(steps[index]?.["if"]).toBe(expectedIf);
	}
	expect(steps[index]).not.toHaveProperty("continue-on-error");
	return index;
}

function browserJob(name: string) {
	const job = parseWorkflow(TEST_WORKFLOW).jobs?.[name];
	expect(job).toMatchObject({ needs: ["wasm"], "runs-on": "macos-latest" });
	expect(job).not.toHaveProperty("if");
	const steps = job?.steps ?? [];
	const download = requiredStep(steps, (step) =>
		String(step.uses).startsWith("actions/download-artifact@"),
	);
	expect(steps[download]?.with).toMatchObject({
		name: "wasm-pkg",
		path: "crates/wasm/pkg",
	});
	return { job, steps, download };
}

describe("GitHub Actions release policy", () => {
	it("requires coverage and both advisory measurement reports before release", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
		expect(workflow.on).toMatchObject({
			workflow_dispatch: {
				inputs: {
					defer_distributed_scale: { type: "boolean", default: false },
				},
			},
		});
		expect(workflow.jobs?.["distributed-scale"]?.if).toBe(
			"github.event_name != 'workflow_dispatch' || github.ref_type != 'branch' || inputs.defer_distributed_scale != true",
		);
		const releaseJob = workflow.jobs?.release;
		expect(releaseJob).toBeDefined();

		const releaseNeeds = new Set(
			(Array.isArray(releaseJob?.needs)
				? releaseJob.needs
				: [releaseJob?.needs]
			).filter((job): job is string => typeof job === "string"),
		);
		expect(releaseNeeds).toEqual(
			new Set([
				"build",
				"interop",
				"native-browsers",
				"parity",
				"coverage",
				"bench-regress",
				"distributed-scale",
				"fuzz",
				"package-consumers",
			]),
		);

		const steps = releaseJob?.steps ?? [];
		for (const [name, report] of [
			["coverage-artifacts", "native-coverage.json"],
			["bench-regress-evidence", "bench-regress-artifact.json"],
			["distributed-scale-evidence", "distributed-scale-artifact.json"],
		] as const) {
			const download = steps.findIndex(
				(step) =>
					String(step.uses).startsWith("actions/download-artifact@") &&
					(step.with as { name?: string } | undefined)?.name === name &&
					(step.with as { path?: string } | undefined)?.path === name,
			);
			const check = steps.findIndex((step) =>
				String(step.run)
					.split("\n")
					.some(
						(line) =>
							line.trim() ===
							`find ${name} -name "${report}" -type f | grep -q . || (echo "::error::Missing ${report}"; exit 1)`,
					),
			);
			expect(download).toBeGreaterThanOrEqual(0);
			expect(check).toBeGreaterThan(download);
			for (const index of [download, check]) {
				expect(steps[index]).not.toHaveProperty("if");
				expect(steps[index]).not.toHaveProperty("continue-on-error");
			}
		}
		for (const [job, command] of [
			["bench-regress", "bun run bench:regress"],
			["distributed-scale", "bun tools/load/distributed-scale.ts"],
		] as const) {
			expect(
				workflow.jobs?.[job]?.steps?.find((step) => step.run === command),
			).toMatchObject({ "continue-on-error": true });
		}
	});

	it("validates the generated interop and parity evidence before their release job uploads", () => {
		const { jobs } = parseWorkflow(RELEASE_WORKFLOW);
		for (const [job, schema, file] of [
			["interop", "playwright-report", "tools/interop/interop-evidence.json"],
			["parity", "parity-evidence", "parity-evidence.json"],
		] as const) {
			const steps = jobs?.[job]?.steps ?? [];
			const scan = steps.findIndex(
				(step) =>
					step.run ===
					`bun scripts/release-evidence.ts scan --schema ${schema} --input ${file}`,
			);
			const upload = steps.findIndex((step) =>
				String(step.uses).startsWith("actions/upload-artifact@"),
			);
			expect(scan).toBeGreaterThanOrEqual(0);
			expect(upload).toBeGreaterThan(scan);
			expect(steps[scan]).not.toHaveProperty("if");
			expect(steps[scan]).not.toHaveProperty("continue-on-error");
		}
	});

	it("R5E17 requires the actual package smoke step to carry the selected runtime pin", () => {
		const channels = readFileSync(
			join(PROJECT_ROOT, ".github/workflows/channels.yml"),
			"utf8",
		);
		for (const [source, job, pin] of [
			[RELEASE_WORKFLOW, "package-consumers", `\${{ matrix.node-version }}`],
			[RELEASE_WORKFLOW, "release", "22.23.1"],
			[PUBLISH_WORKFLOW, "publish", "22.23.1"],
			[channels, "package", "22.23.1"],
		] as const) {
			const steps = parseWorkflow(source).jobs?.[job]?.steps ?? [];
			const matches = steps.filter((step) =>
				commands(step.run).some((line) =>
					/^bun scripts\/test-package-artifact\.ts (?:build|smoke)\b/.test(
						line,
					),
				),
			);
			expect(matches).toHaveLength(1);
			const smoke = matches[0];
			expect(smoke).not.toHaveProperty("if");
			expect(smoke).not.toHaveProperty("continue-on-error");
			expect(
				smoke?.env,
				`runtime pin missing or stale in ${job} smoke`,
			).toMatchObject({ WEBTRANSPORT_PACKAGE_MATRIX_NODE: pin });
		}
	});

	it("R5E19 keeps unfixed HIGH and CRITICAL findings in every blocking Trivy scan", () => {
		const scan = readFileSync(
			join(PROJECT_ROOT, ".github/workflows/trivy.yml"),
			"utf8",
		);
		for (const [workflow, job, label, library] of [
			[scan, "trivy-fs", "Run Trivy filesystem scan", false],
			[scan, "trivy-deps", "Run Trivy dependency scan", true],
			[RELEASE_WORKFLOW, "security", "Trivy filesystem scan", false],
			[
				RELEASE_WORKFLOW,
				"security",
				"Trivy vulnerability scan (libraries)",
				true,
			],
		] as const) {
			const steps = parseWorkflow(workflow).jobs?.[job]?.steps ?? [];
			const index = requiredStep(
				steps,
				(step) =>
					step.name === label &&
					String(step.uses).startsWith("aquasecurity/trivy-action@"),
			);
			expect(
				steps[index]?.with,
				`mandatory findings missing from ${label}`,
			).toMatchObject({
				"scan-type": "fs",
				"scan-ref": ".",
				"ignore-unfixed": false,
				severity: "CRITICAL,HIGH",
				"exit-code": "1",
				...(library ? { scanners: "vuln", "vuln-type": "library" } : {}),
			});
		}
	});

	it("makes exact package consumers release-blocking for the release workflow across all supported operating systems", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
		const packageConsumers = workflow.jobs?.["package-consumers"];
		const releaseJob = workflow.jobs?.release;
		expect(packageConsumers).toBeDefined();
		expect(releaseJob).toBeDefined();

		const releaseNeeds = Array.isArray(releaseJob?.needs)
			? releaseJob.needs
			: [releaseJob?.needs].filter(Boolean);
		expect(releaseNeeds).toContain("package-consumers");

		const lanes = packageConsumers?.strategy?.matrix?.include ?? [];
		expect(lanes).toHaveLength(9);
		expect(
			new Set(
				lanes.map(
					(lane) =>
						`${String(lane.os ?? "")}:${String(lane["node-version"] ?? "")}`,
				),
			),
		).toEqual(
			new Set([
				"ubuntu-24.04:18.20.4",
				"ubuntu-24.04:20.19.0",
				"ubuntu-24.04:22.23.1",
				"macos-latest:18.20.4",
				"macos-latest:20.19.0",
				"macos-latest:22.23.1",
				"windows-latest:18.20.4",
				"windows-latest:20.19.0",
				"windows-latest:22.23.1",
			]),
		);
		for (const lane of lanes) {
			expect(RELEASE_TOOLCHAIN.node).toContain(String(lane["node-version"]));
		}
	});

	it("R5E20 manual Pages dispatch cannot deploy a development build", () => {
		const pages = parseWorkflow(
			readFileSync(join(PROJECT_ROOT, ".github/workflows/pages.yml"), "utf8"),
		);
		expect(pages.on).toHaveProperty("workflow_dispatch");
		expect(pages.jobs?.build?.if, "Pages dispatch must require main").toBe(
			"github.ref == 'refs/heads/main'",
		);
		expect(pages.jobs?.deploy?.needs).toBe("build");
		expect(pages.jobs?.deploy).not.toHaveProperty("if");
	});

	it("pins the release exact-package path to the Rust and wasm policy toolchain", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
		const releaseJob = workflow.jobs?.release;
		const steps = releaseJob?.steps ?? [];
		const rustStep = steps.find(
			(step) =>
				step.uses ===
				"dtolnay/rust-toolchain@4cda84d5c5c54efe2404f9d843567869ab1699d4",
		);
		expect(rustStep).toBeDefined();
		expect(rustStep?.with).toEqual({
			toolchain: RELEASE_TOOLCHAIN.rust[0],
			targets: "wasm32-unknown-unknown",
		});

		expect(releaseJob?.env?.CC_wasm32_unknown_unknown).toBe("clang");
		expect(releaseJob?.env?.AR_wasm32_unknown_unknown).toBe("llvm-ar");
		for (const command of [
			"bash scripts/install-wasm-ubuntu.sh",
			`cargo install wasm-bindgen-cli --version ${RELEASE_TOOLCHAIN.wasmBindgen[0]} --locked`,
		]) {
			const install = steps.findIndex((step) =>
				String(step.run).includes(command),
			);
			const build = steps.findIndex((step) =>
				String(step.run).includes("test-package-artifact.ts build"),
			);
			expect(install).toBeGreaterThanOrEqual(0);
			expect(install).toBeLessThan(build);
		}
	});

	it("keeps exact-package consumers in CI aligned with the declared Node engine floor", () => {
		expect(WEBTRANSPORT_PACKAGE_JSON.engines?.node).toBe(">=18");

		const workflow = parseWorkflow(TEST_WORKFLOW);
		const packageConsumers = workflow.jobs?.["package-consumers"];
		expect(packageConsumers).toBeDefined();

		const lanes = packageConsumers?.strategy?.matrix?.include ?? [];
		expect(lanes).toHaveLength(9);
		expect(
			new Set(
				lanes.map(
					(lane) =>
						`${String(lane.os ?? "")}:${String(lane["node-version"] ?? "")}`,
				),
			),
		).toEqual(
			new Set([
				"ubuntu-24.04:18.20.4",
				"ubuntu-24.04:20.19.0",
				"ubuntu-24.04:22.23.1",
				"macos-latest:18.20.4",
				"macos-latest:20.19.0",
				"macos-latest:22.23.1",
				"windows-latest:18.20.4",
				"windows-latest:20.19.0",
				"windows-latest:22.23.1",
			]),
		);
	});

	it("resolves local CI cargo commands through the release toolchain policy", () => {
		const local = commands(LOCAL_CI_SCRIPT);
		expect(local[0]).toBe("set -euo pipefail");
		expect(
			local.find(
				(line) => line.startsWith("node -e") && line.includes("policy.rust[0]"),
			),
		).toContain(".github/release-toolchain.json");
		expect(local).toContain('export RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN"');
		expect(local).toContain('cargo +"$RUST_TOOLCHAIN" fmt --check');
		const build = local.indexOf(
			'rustup run "$RUST_TOOLCHAIN" bun run build:native',
		);
		expect(build).toBeGreaterThanOrEqual(0);
		expect(local.indexOf("bun run test:packages:cold-loop")).toBeGreaterThan(
			build,
		);
		expect(
			local.find(
				(line) =>
					line.startsWith("node -e") && line.includes("policy.cargoAudit[0]"),
			),
		).toContain(".github/release-toolchain.json");
		expect(local).toContain('RUST_TOOLCHAIN="$RUST_VERSION"');
		expect(local).toContain(
			'cargo install cargo-audit --locked --version "$CARGO_AUDIT_VERSION"',
		);
		expect(local).toContain('cargo +"$RUST_TOOLCHAIN" audit');
		expect(local).toContain(
			'cargo +"$RUST_TOOLCHAIN" audit --file crates/wasm/Cargo.lock',
		);
	});

	for (const [job, folder, name] of [
		["parity", "shipped-prebuilds", "webtransport-native.linux-x64-gnu.node"],
		["interop", "shipped-prebuilds", "webtransport-native.linux-x64-gnu.node"],
		[
			"native-browsers",
			"native-browser",
			"webtransport-native.darwin-arm64.node",
		],
	] as const) {
		it(`verifies the exact shipped addon before exporting it for ${job}`, () => {
			const steps = parseWorkflow(RELEASE_WORKFLOW).jobs?.[job]?.steps ?? [];
			const verify = requiredStep(steps, (step) =>
				String(step.run).includes("bun scripts/verify-shipped-addon.ts"),
			);
			expect(commands(steps[verify]?.run)).toEqual([
				"set -euo pipefail",
				`dir="$RUNNER_TEMP/${folder}"`,
				`name=${name}`,
				...(job === "native-browsers" ? [] : ['test -f "$dir/$name"']),
				'bun scripts/verify-shipped-addon.ts "$dir" "$name"',
				'echo "WEBTRANSPORT_NATIVE_ADDON_PATH=$dir/$name" >> "$GITHUB_ENV"',
			]);
			const dir = mkdtempSync(join(tmpdir(), "shipped addon "));
			try {
				const digest = createHash("sha256").update("verified").digest("hex");
				const line = `${digest}  ${name}\n`;
				const run = (manifest: string) => {
					writeFileSync(join(dir, "SHA256SUMS"), manifest);
					return spawnSync(
						process.execPath,
						["scripts/verify-shipped-addon.ts", dir, name],
						{
							cwd: PROJECT_ROOT,
							encoding: "utf8",
							timeout: 5000,
						},
					);
				};
				writeFileSync(join(dir, name), "verified");
				const valid = run(line);
				expect(valid.status, valid.stderr).toBe(0);
				const other = "webtransport-native.win32-x64-msvc.node";
				writeFileSync(join(dir, other), "other-platform");
				const otherDigest = createHash("sha256")
					.update("other-platform")
					.digest("hex");
				const otherLine = otherDigest + "  " + other + "\n";
				const combined = run(otherLine + line);
				expect(combined.status, "target digest after foreign digest").toBe(0);
				const reversed = run(line + otherLine);
				expect(reversed.status, "target digest before foreign digest").toBe(0);
				const duplicate = run(line + line);
				expect(duplicate.status, "duplicate checksum must fail").toBe(1);
				expect(duplicate.stderr).toContain("duplicate addon checksum entry");
				const malformed = run(line.replace("  ", " "));
				expect(malformed.status, "malformed checksum must fail").toBe(1);
				expect(malformed.stderr).toContain("invalid addon checksum entry");
				const decoy = name.replace(".", "X");
				writeFileSync(join(dir, decoy), "verified");
				const substituted = run(line.replace(name, decoy));
				expect(substituted.status, "lookalike checksum must fail").toBe(1);
				expect(substituted.stderr).toContain(
					"missing exact addon checksum entry",
				);
				writeFileSync(join(dir, name), "changed");
				const tampered = run(line);
				expect(tampered.status, "wrong addon bytes must fail").toBe(1);
				expect(tampered.stderr).toContain("shipped addon digest mismatch");
				writeFileSync(join(dir, name), "verified");
				const swapped = run(
					otherLine.replace(other, name) + line.replace(name, other),
				);
				expect(
					swapped.status,
					"reject a digest belonging to another platform",
				).toBe(1);
				expect(swapped.stderr).toContain("shipped addon digest mismatch");
			} finally {
				rmSync(dir, { recursive: true, force: true });
			}
		});
	}

	it("runs all six native browsers in bounded pairs and keeps failures and evidence independent", () => {
		const job = parseWorkflow(RELEASE_WORKFLOW).jobs?.["native-browsers"];
		expect(job).toMatchObject({
			needs: "build",
			"runs-on": "macos-latest",
			"timeout-minutes": 10,
			strategy: { "fail-fast": false },
		});
		expect(job).not.toHaveProperty("if");
		expect(job).not.toHaveProperty("continue-on-error");
		expect(job?.strategy?.matrix).toEqual({
			include: [
				{ installed: "chrome", downloaded: "edge" },
				{ installed: "firefox", downloaded: "opera" },
				{ installed: "safari", downloaded: "brave" },
			],
		});
		const steps = job?.steps ?? [];
		const download = requiredStep(steps, (step) =>
			String(step.uses).startsWith("actions/download-artifact@"),
		);
		expect(steps[download]?.with).toEqual({
			name: "prebuilds-darwin-arm64",
			path: "${{ runner.temp }}/native-browser",
		});
		const verify = requiredStep(steps, (step) => step.id === "verify");
		expect(verify).toBeGreaterThan(download);
		expect(commands(steps[verify]?.run)).toEqual([
			"set -euo pipefail",
			'dir="$RUNNER_TEMP/native-browser"',
			"name=webtransport-native.darwin-arm64.node",
			'bun scripts/verify-shipped-addon.ts "$dir" "$name"',
			'echo "WEBTRANSPORT_NATIVE_ADDON_PATH=$dir/$name" >> "$GITHUB_ENV"',
		]);
		const first = requiredStep(steps, (step) => step.id === "installed");
		expect(first).toBeGreaterThan(verify);
		const second = steps.findIndex((step) => step.id === "downloaded");
		expect(second).toBeGreaterThan(first);
		expect(steps[second]?.if).toBe(
			"${{ !cancelled() && steps.verify.outcome == 'success' }}",
		);
		const uploads = steps
			.slice(second + 1)
			.filter((step) =>
				String(step.uses).startsWith("actions/upload-artifact@"),
			);
		expect(uploads).toHaveLength(2);
		for (const [index, slot] of ["installed", "downloaded"].entries()) {
			const browser = "${{ matrix." + slot + " }}";
			const probe = steps[index === 0 ? first : second];
			expect(probe).toMatchObject({
				env: { BROWSER: browser },
				run: 'bash tools/interop/run-native-desktop.sh "$BROWSER"',
				"timeout-minutes": index === 0 ? 2 : 5,
			});
			expect(probe).not.toHaveProperty("continue-on-error");
			expect(uploads[index]).not.toHaveProperty("continue-on-error");
			expect(uploads[index]?.if).toBe(
				"${{ !cancelled() && steps." + slot + ".outcome == 'success' }}",
			);
			expect(uploads[index]?.with).toEqual({
				name: `native-browser-${browser}`,
				path: `.release-evidence/browsers/${browser}.json`,
				"if-no-files-found": "error",
			});
		}
	});

	it("runs the WASM interop checks in the installed Safari, Firefox and Chrome on macOS", () => {
		const { job, steps, download } = browserJob("wasm-installed-browsers");
		expect(job?.strategy).toMatchObject({
			"fail-fast": false,
			matrix: { browser: ["safari", "firefox", "chrome"] },
		});
		const run = requiredStep(steps, (step) =>
			commands(step.run).includes('bun run "test:wasm-server:$BROWSER"'),
		);
		expect(run).toBeGreaterThan(download);
		expect(steps[run]?.env).toMatchObject({
			BROWSER: `\${{ matrix.browser }}`,
		});
		const interopPackage = JSON.parse(
			readFileSync(
				join(PROJECT_ROOT, "tools", "interop", "package.json"),
				"utf8",
			),
		) as { scripts?: Record<string, string> };
		for (const browser of ["safari", "firefox", "chrome"]) {
			expect(interopPackage.scripts?.[`test:wasm-server:${browser}`]).toBe(
				`bun run installed-browser-wasm.ts ${browser}`,
			);
		}
		const runner = readFileSync(
			join(PROJECT_ROOT, "tools", "interop", "installed-browser-wasm.ts"),
			"utf8",
		);
		// The real browsers, opened without WebDriver, with every wait bounded,
		// Firefox and Chrome on throwaway profiles, and no flag that relaxes
		// certificate checks.
		const launch = runner
			.slice(runner.indexOf("async function openBrowser("))
			.replace(/\/\/[^\n]*/g, "")
			.replace(/\s+/g, " ");
		expect(launch).toContain(
			'if (browser === "safari") { const opened = Bun.spawn(["open", "-a", "Safari", url]',
		);
		expect(launch).toContain(
			'const profile = await mkdtemp(join(tmpdir(), "wt-firefox-profile-"));',
		);
		expect(launch).toContain(
			'Bun.spawn( [ firefoxBin, "-headless", "-no-remote", "-new-instance", "-profile", profile, url, ]',
		);
		expect(launch).toContain(
			'if (browser === "chrome") { const profile = await mkdtemp(join(tmpdir(), "wt-chrome-profile-")); return launchProfile(profile, () => { const chrome = Bun.spawn( [ chromeBin, "--headless=new", `--user-data-dir=$' +
				"{profile}`",
		);
		expect(runner).not.toContain("ignore-certificate-errors");
		expect(launch).toContain(
			"const report = await Promise.race([ delivered, Bun.sleep(RESULT_MS).then(",
		);
	});

	it("runs the WASM interop specs in WebKit on macOS against the wasm job's package", () => {
		const { steps, download } = browserJob("wasm-webkit");
		const run = requiredStep(steps, (step) =>
			commands(step.run).includes(
				"WASM_INTEROP_BROWSER=webkit bun run playwright test -c playwright.wasm.config.ts",
			),
		);
		expect(run).toBeGreaterThan(download);
		const lines = commands(steps[run]?.run);
		expect(
			lines.indexOf("bun run playwright install webkit"),
		).toBeGreaterThanOrEqual(0);
		expect(lines.at(-1)).toBe(
			"WASM_INTEROP_BROWSER=webkit bun run playwright test -c playwright.wasm.config.ts",
		);
		const producers = parseWorkflow(TEST_WORKFLOW).jobs?.wasm?.steps ?? [];
		requiredStep(
			producers,
			(step) =>
				String(step.uses).startsWith("actions/upload-artifact@") &&
				(step.with as { name?: string })?.name === "wasm-pkg" &&
				(step.with as { path?: string })?.path === "crates/wasm/pkg/",
		);
	});

	it("runs the WASM interop specs in Firefox as well as Chromium", () => {
		const steps = parseWorkflow(TEST_WORKFLOW).jobs?.wasm?.steps ?? [];
		const firefox = requiredStep(steps, (step) =>
			commands(step.run).includes(
				"WASM_INTEROP_BROWSER=firefox bun run playwright test -c playwright.wasm.config.ts",
			),
		);
		expect(commands(steps[firefox]?.run).slice(-4)).toEqual([
			"bash ../../scripts/verify-firefox-ubuntu.sh",
			"bun run playwright install-deps --dry-run firefox",
			"bun run playwright install firefox",
			"WASM_INTEROP_BROWSER=firefox bun run playwright test -c playwright.wasm.config.ts",
		]);
		requiredStep(steps, (step) =>
			commands(step.run).includes(
				"INTEROP_EVIDENCE=1 bun run playwright test -c playwright.wasm.config.ts",
			),
		);
		const config = readFileSync(
			join(PROJECT_ROOT, "tools", "interop", "playwright.wasm.config.ts"),
			"utf8",
		);
		expect(config).toContain(
			'const requested = process.env.WASM_INTEROP_BROWSER ?? "chromium";',
		);
		expect(config).toContain("const browserName = requested as Browser;");
		expect(config).toMatch(
			/projects:\s*\[\s*\{[^}]*\}[^}]*use:\s*\{ browserName \}/,
		);
	});

	it("runs both vendored suites on every supported OS and in local CI", () => {
		const job = parseWorkflow(TEST_WORKFLOW).jobs?.test;
		expect(job?.strategy?.matrix?.os).toEqual([
			"ubuntu-24.04",
			"macos-latest",
			"windows-latest",
		]);
		expect(job?.strategy?.matrix?.bun).toEqual(
			RELEASE_TOOLCHAIN.bun.slice(0, 1),
		);
		const truth = job?.steps?.find(
			(step) => step.run === "bun scripts/check-doc-truth.ts",
		);
		expect(truth).toBeDefined();
		expect(truth).not.toHaveProperty("if");
		expect(truth).not.toHaveProperty("continue-on-error");
		for (const command of [
			"test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport --features dangerous-configuration,self-signed,quinn",
			"test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml",
		]) {
			expect(job?.steps?.some((step) => step.run === `cargo ${command}`)).toBe(
				false,
			);
			const macos = parseWorkflow(TEST_WORKFLOW).jobs?.["macos-rust-checks"];
			expect(macos).toMatchObject({ "runs-on": "macos-latest" });
			expect(macos).not.toHaveProperty("if");
			const macosFork = macos?.steps?.find((s) => s.run === `cargo ${command}`);
			expect(macosFork).toBeDefined();
			expect(macosFork).not.toHaveProperty("if");
			expect(macosFork).not.toHaveProperty("continue-on-error");
			const windows = parseWorkflow(TEST_WORKFLOW).jobs?.["windows-forks"];
			expect(windows).toMatchObject({ "runs-on": "windows-latest" });
			expect(windows).not.toHaveProperty("if");
			const fork = windows?.steps?.find((s) => s.run === `cargo ${command}`);
			expect(fork).toBeDefined();
			expect(fork).not.toHaveProperty("if");
			expect(commands(LOCAL_CI_SCRIPT)).toContain(
				`cargo +"$RUST_TOOLCHAIN" ${command}`,
			);
		}
	});

	it("runs the WASM engine and its Chromium interop in local CI", () => {
		for (const step of [
			'cargo +"$RUST_TOOLCHAIN" test --manifest-path crates/wasm/Cargo.toml',
			"WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm",
			"WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm:interop",
			"bun run test:interop:wasm-server",
		]) {
			expect(commands(LOCAL_CI_SCRIPT)).toContain(step);
		}
		expect(ROOT_PACKAGE_JSON.scripts?.["test:interop:wasm-server"]).toBe(
			"bun run build:wasm && cd tools/interop && bunx playwright test -c playwright.wasm.config.ts",
		);
	});

	it("makes the documented native build resolve the exact release Rust toolchain", () => {
		expect(ROOT_PACKAGE_JSON.scripts?.["build:native"]).toBe(
			"bun scripts/build-native.ts",
		);
		expect(ROOT_PACKAGE_JSON.devDependencies?.["@napi-rs/cli"]).toBe(
			RELEASE_TOOLCHAIN.napiRsCli[0],
		);
		const source = NATIVE_BUILD_SCRIPT.replace(/\/\/[^\n]*/g, "").replace(
			/\s+/g,
			" ",
		);
		expect(source).toContain(
			'const policyPath = resolve(root, ".github", "release-toolchain.json"); const policy = JSON.parse( readFileSync(policyPath, "utf8"), )',
		);
		expect(source).toContain("const rustToolchain = policy.rust[0];");
		expect(source).toContain(
			'const napiCliDir = resolve(root, "node_modules", "@napi-rs", "cli");',
		);
		expect(source).toContain(
			'const child = Bun.spawn( [ "rustup", "run", rustToolchain, "bun", resolve(napiCliDir, napiCliBin), "build",',
		);
		expect(source).not.toMatch(/"bun",\s*"x",\s*"@napi-rs\/cli"/);
	});

	it("binds rustup-resolved toolchains before cargo work in both entrypoints", () => {
		const source = NATIVE_BUILD_SCRIPT.replace(/\/\/[^\n]*/g, "").replace(
			/\s+/g,
			" ",
		);
		for (const snippet of [
			'import { bindReleaseToolchain } from "./rust-toolchain-bind.ts";',
			"const bind = bindReleaseToolchain({ version: rustToolchain, env: process.env, cwd: root, });",
			"const cargo = [bind.cargo];",
			'[bind.rustc, "-vV"]',
			'"metadata", "--format-version", "1", "--no-deps"',
			'"--cwd", "crates/native", "--platform", "--profile", profile,',
		]) {
			expect(source).toContain(snippet);
		}
		expect(source.match(/env: bind\.env/g)?.length ?? 0).toBeGreaterThanOrEqual(
			4,
		);
		expect(source.indexOf("bindReleaseToolchain(")).toBeLessThan(
			source.indexOf('"metadata"'),
		);
		const wasm = readFileSync(
			join(PROJECT_ROOT, "crates", "wasm", "build-wasm.sh"),
			"utf8",
		);
		for (const snippet of [
			'which --toolchain "$RELEASE_RUST_TOOLCHAIN" rustc',
			'which --toolchain "$RELEASE_RUST_TOOLCHAIN" cargo',
			'which --toolchain "$RELEASE_RUST_TOOLCHAIN" rustdoc',
			'export RUSTC="$RUSTC_WIN" RUSTDOC="$RUSTDOC_WIN"',
			'PATH="$(dirname "$CARGO_ABS"):$PATH"',
			"path must be absolute",
			"--target wasm32-unknown-unknown --emit=metadata",
			"cannot compile a probe for wasm32-unknown-unknown",
			"MSYS/Cygwin shells need cygpath",
			"--version exited nonzero",
			'"$CYGPATH_BIN" -u --',
			'"$CYGPATH_BIN" -m --',
			"does not identify the same file",
		]) {
			expect(wasm).toContain(snippet);
		}
		expect(
			wasm.match(/require_exact_tool "\$RUSTDOC_ABS" rustdoc/g)?.length ?? 0,
		).toBeGreaterThanOrEqual(2);
		// Both binding branches must normalize through cygpath before any use.
		expect(
			wasm.match(/to_shell_path "\$RUSTC_ABS" rustc/g)?.length ?? 0,
		).toBeGreaterThanOrEqual(2);
		expect(
			wasm.match(/to_windows_path "\$RUSTC_ABS" rustc/g)?.length ?? 0,
		).toBeGreaterThanOrEqual(2);
		expect(
			wasm.match(/--version exited nonzero/g)?.length ?? 0,
		).toBeGreaterThanOrEqual(2);
		expect(wasm.indexOf('require_exact_tool "$CARGO_ABS" cargo')).toBeLessThan(
			wasm.indexOf("metadata --format-version"),
		);
		expect(wasm.indexOf('export RUSTC="$RUSTC_WIN"')).toBeLessThan(
			wasm.indexOf("metadata --format-version"),
		);
	});

	it.skipIf(process.platform === "win32")(
		"binds through POSIX shims: hostile PATH, spaces, stale or missing tools, wrapper runs the selected compiler",
		() => {
			const version = RELEASE_TOOLCHAIN.rust[0];
			if (!version) {
				throw new Error("release toolchain policy has no Rust version");
			}
			const root = mkdtempSync(join(tmpdir(), "bind100-"));
			try {
				const brew = join(root, "opt homebrew bin");
				const rustupBin = join(root, "rustup bin");
				const distroBin = join(root, "distro bin");
				const noRustdocBin = join(root, "no rustdoc bin");
				const toolchain = join(root, "My Tools", "toolchains", version);
				for (const dir of [
					brew,
					rustupBin,
					distroBin,
					noRustdocBin,
					toolchain,
				]) {
					mkdirSync(dir, { recursive: true });
				}
				const fake = (file: string, body: string) =>
					writeFileSync(file, "#!/bin/sh\nset -eu\n" + body + "\n", {
						mode: 0o755,
					});
				fake(join(brew, "rustc"), 'echo "rustc 1.94.0 (brew)"');
				fake(
					join(rustupBin, "rustup"),
					[
						'if [ "$1" = --version ]; then echo "rustup 1.28.2 (shim)"; exit 0; fi',
						'if [ "$1" = which ] && [ "$2" = --toolchain ]; then',
						`if [ "$3" != "${version}" ]; then exit 3; fi`,
						'case "$4" in',
						'rustc) echo "$TOOLCHAIN_DIR/rustc" ;;',
						'cargo) echo "$TOOLCHAIN_DIR/cargo" ;;',
						'rustdoc) echo "$TOOLCHAIN_DIR/rustdoc" ;;',
						"*) exit 4 ;;",
						"esac",
						"exit 0",
						"fi",
						"exit 5",
					].join("\n"),
				);
				for (const tool of ["rustc", "cargo", "rustdoc"]) {
					fake(join(toolchain, tool), `echo "${tool} $TOOL_VERSION (shim)"`);
				}
				fake(
					join(rustupBin, "sccache"),
					['echo "wrapper $1" >> "$WRAPPER_LOG"', 'exec "$@"'].join("\n"),
				);
				fake(
					join(distroBin, "rustc"),
					[
						'case "$*" in',
						'*"--target wasm32-unknown-unknown"*) exit 7 ;;',
						'*) echo "rustc $TOOL_VERSION (distro)" ;;',
						"esac",
					].join("\n"),
				);
				const distroUtils = [
					"bash",
					"mktemp",
					"head",
					"dirname",
					"sort",
					"ls",
					"cat",
					"rm",
				];
				for (const dir of [rustupBin, distroBin, noRustdocBin]) {
					symlinkSync(Bun.which("bun") ?? "bun", join(dir, "bun"));
					for (const util of distroUtils) {
						const utilPath = Bun.which(util);
						if (utilPath) {
							symlinkSync(utilPath, join(dir, util));
						}
					}
				}
				fake(join(distroBin, "cargo"), 'echo "cargo $TOOL_VERSION (distro)"');
				fake(
					join(distroBin, "rustdoc"),
					'echo "rustdoc $TOOL_VERSION (distro)"',
				);
				for (const tool of ["rustc", "cargo"]) {
					fake(
						join(noRustdocBin, tool),
						`echo "${tool} $TOOL_VERSION (distro)"`,
					);
				}
				const baseEnv = {
					PATH: `${brew}${delimiter}${rustupBin}`,
					TMPDIR: root,
					TOOLCHAIN_DIR: toolchain,
					TOOL_VERSION: version,
					RUSTC: join(brew, "rustc"),
					RUSTC_WRAPPER: "sccache",
					WRAPPER_LOG: join(root, "wrapper-log.txt"),
				};
				const bound = bindReleaseToolchain({
					version,
					env: baseEnv,
					cwd: root,
				});
				expect(
					bound.rustc,
					"rustup-resolved tools win over Homebrew PATH",
				).toBe(join(toolchain, "rustc"));
				expect(bound.cargo).toBe(join(toolchain, "cargo"));
				expect(bound.rustdoc).toBe(join(toolchain, "rustdoc"));
				expect(bound.env.RUSTC, "stale RUSTC is replaced").toBe(
					join(toolchain, "rustc"),
				);
				expect(bound.env.RUSTDOC).toBe(join(toolchain, "rustdoc"));
				expect(bound.env.RUSTC_WRAPPER, "sccache wrapper survives").toBe(
					"sccache",
				);
				expect(bound.env.RUSTUP_TOOLCHAIN).toBe(version);
				expect(
					Object.keys(bound.env).filter((k) => k.toLowerCase() === "path"),
				).toEqual(["PATH"]);
				expect(
					(bound.env.PATH ?? "").startsWith(`${toolchain}${delimiter}`),
					"selected toolchain bin dir is prepended",
				).toBe(true);
				expect(bound.wrapper).toBe(join(rustupBin, "sccache"));
				expect(
					readFileSync(join(root, "wrapper-log.txt"), "utf8"),
					"wrapper was executed with the absolute selected rustc",
				).toContain(`wrapper ${join(toolchain, "rustc")}`);
				for (const stale of ["1.100.10", "1.100.1-nightly", "1.95.0"]) {
					expect(() =>
						bindReleaseToolchain({
							version,
							env: { ...baseEnv, TOOL_VERSION: stale },
							cwd: root,
						}),
					).toThrow(/version mismatch: expected/);
				}
				expect(() =>
					bindReleaseToolchain({
						version,
						env: { ...baseEnv, TOOLCHAIN_DIR: join(root, "absent") },
						cwd: root,
					}),
				).toThrow(/did not resolve to an installed path/);
				expect(() =>
					bindReleaseToolchain({
						version,
						env: { ...baseEnv, PATH: brew },
						cwd: root,
					}),
				).toThrow(/rustup is required to pin Rust/);
				expect(() =>
					bindReleaseToolchain({
						version,
						env: { ...baseEnv, RUSTC_WRAPPER: "no-such-ccache" },
						cwd: root,
					}),
				).toThrow(/not resolvable on the bound PATH/);
				expect(() =>
					bindReleaseToolchain({ version: "", env: {}, cwd: root }),
				).toThrow(/version is empty/);
				expect(
					bindReleaseToolchain({
						version,
						env: {
							...baseEnv,
							RUSTC_WRAPPER: undefined,
							Rustc_WRAPPER: "sccache",
						},
						cwd: root,
					}).wrapper,
					"POSIX reads only the exact RUSTC_WRAPPER key",
				).toBeNull();

				const nativeRun = (path: string, extra: Record<string, string>) =>
					spawnSync(
						process.execPath,
						[join(PROJECT_ROOT, "scripts/build-native.ts")],
						{
							cwd: PROJECT_ROOT,
							encoding: "utf8",
							timeout: 5000,
							env: { PATH: path, TMPDIR: root, ...extra },
						},
					);
				const hostileNative = nativeRun(brew, {});
				expect(hostileNative.status).not.toBe(0);
				expect(
					hostileNative.stderr,
					"missing rustup fails the pinned native build before cargo or napi work",
				).toContain("rustup is required to pin Rust");
				const staleNative = nativeRun(`${rustupBin}${delimiter}${brew}`, {
					TOOLCHAIN_DIR: toolchain,
					TOOL_VERSION: "1.95.0",
				});
				expect(staleNative.status).not.toBe(0);
				expect(
					staleNative.stderr,
					"stale rustc under the pinned toolchain name fails before metadata",
				).toContain("rustc version mismatch: expected");
				const wrapperLog = join(root, "wrapper-log-e2e.txt");
				const wrapperNative = nativeRun(`${rustupBin}${delimiter}${brew}`, {
					TOOLCHAIN_DIR: toolchain,
					TOOL_VERSION: version,
					RUSTC_WRAPPER: "sccache",
					WRAPPER_LOG: wrapperLog,
				});
				expect(wrapperNative.status).not.toBe(0);
				expect(
					readFileSync(wrapperLog, "utf8"),
					"the real build-native run verified RUSTC_WRAPPER against the absolute selected compiler",
				).toContain(`wrapper ${join(toolchain, "rustc")}`);

				const wasmRun = (path: string, extra: Record<string, string>) =>
					spawnSync(
						join(PROJECT_ROOT, "crates", "wasm", "build-wasm.sh"),
						["pkg"],
						{
							encoding: "utf8",
							timeout: 5000,
							env: { PATH: path, TMPDIR: root, ...extra },
						},
					);
				const staleWasm = wasmRun(`${rustupBin}${delimiter}${brew}`, {
					TOOLCHAIN_DIR: toolchain,
					TOOL_VERSION: "1.95.0",
				});
				expect(staleWasm.status, staleWasm.stderr).not.toBe(0);
				expect(
					staleWasm.stderr,
					"rustup WASM path verifies exact tool versions before cargo metadata",
				).toContain("rustc version mismatch: expected");
				const brokenProbeWasm = wasmRun(`${distroBin}${delimiter}${brew}`, {
					TOOL_VERSION: version,
				});
				expect(brokenProbeWasm.status, brokenProbeWasm.stderr).not.toBe(0);
				expect(
					brokenProbeWasm.stderr,
					"non-rustup WASM requires a real wasm32 target compile",
				).toContain("cannot compile a probe for wasm32-unknown-unknown");
				const noRustdocWasm = wasmRun(`${noRustdocBin}${delimiter}${brew}`, {
					TOOL_VERSION: version,
				});
				expect(noRustdocWasm.status, noRustdocWasm.stderr).not.toBe(0);
				expect(
					noRustdocWasm.stderr,
					"non-rustup WASM also enforces an exact rustdoc",
				).toContain(`rustdoc for Rust ${version} not found`);
			} finally {
				rmSync(root, { recursive: true, force: true });
			}
		},
	);

	it.skipIf(process.platform === "win32")(
		"normalizes drive-rooted Windows tool paths only on verified MSYS/Cygwin shells",
		() => {
			const version = RELEASE_TOOLCHAIN.rust[0];
			if (!version) {
				throw new Error("release toolchain pin missing");
			}
			const root = mkdtempSync(join(tmpdir(), "win100-"));
			try {
				const fake = join(root, "fake bin");
				const noCyg = join(root, "fake no cyg");
				const posixDir = join(root, "My Tools", "tc");
				const drive = "C:/Users/My Tools/tc";
				const driveBack = "C:\\Users\\My Tools\\tc";
				const driveDrift = "C:/Users/My Tools/tc-drift";
				const execLog = join(root, "exec.log");
				const rustcLog = join(root, "rustc.log");
				mkdirSync(fake, { recursive: true });
				mkdirSync(noCyg, { recursive: true });
				mkdirSync(posixDir, { recursive: true });
				const bunPath = Bun.which("bun");
				expect(bunPath).toBeTruthy();
				symlinkSync(String(bunPath), join(fake, "bun"));
				for (const tool of ["uname", "rustup", "bun"]) {
					symlinkSync(join(fake, tool), join(noCyg, tool));
				}
				const writeShim = (dir: string, name: string, body: string) =>
					writeFileSync(join(dir, name), `#!/bin/bash\n${body}\n`, {
						mode: 0o755,
					});
				writeShim(fake, "uname", 'echo "${UNAME_OUT:-Linux}"');
				writeShim(
					fake,
					"cygpath",
					[
						"mode=$1; path=$3",
						'if [ -n "${CYGPATH_FAIL:-}" ] && [ "$mode" = -u ]; then echo bogus; exit 7; fi',
						'if [ -n "${CYGPATH_EMPTY:-}" ] && [ "$mode" = -u ]; then exit 0; fi',
						'if [ -n "${CYGPATH_NONABS:-}" ] && [ "$mode" = -u ]; then echo "tools/wrong/rustc.exe"; exit 0; fi',
						"norm=${path//\\\\/\\/}",
						"case $mode in",
						"  -u)",
						"    case $norm in",
						`      "${driveDrift}"*) echo "${posixDir}\${norm#"${driveDrift}"}-drift" ;;`,
						`      "${drive}"*) echo "${posixDir}\${norm#"${drive}"}" ;;`,
						'      *) echo "$norm" ;;',
						"    esac ;;",
						"  -m)",
						'    if [ -n "${CYGPATH_DRIFT:-}" ]; then',
						`      case $path in "${posixDir}"*) echo "${driveDrift}\${path#"${posixDir}"}" ;; *) echo "$path" ;; esac`,
						"    else",
						`      case $path in "${posixDir}"*) echo "${drive}\${path#"${posixDir}"}" ;; *) echo "$path" ;; esac`,
						"    fi ;;",
						"esac",
					].join("\n"),
				);
				writeShim(
					fake,
					"rustup",
					[
						'if [ "$1" = --version ]; then echo "rustup 1.28.2 (win100 shim)"; [ -n "${RUSTUP_FAIL:-}" ] && exit 4; exit 0; fi',
						'if [ "$1" = which ]; then tool=$4; case "$WIN_STYLE" in',
						'  slash) echo "$WIN_DRIVE/$tool.exe" ;;',
						'back) printf \'%s\\\\%s.exe\\n\' "$WIN_DRIVE_BACK" "$tool" ;;',
						'  driverel) echo "C:$tool.exe" ;;',
						'  relative) echo "tools/$tool.exe" ;;',
						'  posix) echo "$WIN_POSIX/$tool.exe" ;;',
						"esac; exit 0; fi",
						'if [ "$1" = target ]; then echo wasm32-unknown-unknown; exit 0; fi',
						"exit 9",
					].join("\n"),
				);
				for (const tool of ["rustc", "cargo", "rustdoc"]) {
					writeShim(
						posixDir,
						`${tool}.exe`,
						[
							'echo "$0" >> "$EXEC_LOG"',
							'if [ "$1" = --version ]; then',
							"  name=${0##*/}; name=${name%.exe}",
							'  echo "$name $TOOL_VERSION (win100 shim)"',
							'  if [ "$name" = cargo ]; then echo "RUSTC=$RUSTC" >> "$RUSTC_LOG"; fi',
							'  if [ "$name" = rustc ] && [ -n "${TOOL_FAIL:-}" ]; then exit 6; fi',
							"  exit 0",
							"fi",
							"exit 0",
						].join("\n"),
					);
				}
				expect(existsSync(join(noCyg, "uname"))).toBe(true);
				expect(existsSync(join(noCyg, "cygpath"))).toBe(false);
				const baseEnv: Record<string, string> = {
					TMPDIR: root,
					HOME: root,
					TOOL_VERSION: version,
					EXEC_LOG: execLog,
					RUSTC_LOG: rustcLog,
					WIN_POSIX: posixDir,
					WIN_DRIVE: drive,
					WIN_DRIVE_BACK: driveBack,
					UNAME_OUT: "MINGW64_NT-10.0-19045",
					WIN_STYLE: "slash",
				};
				const runWin = (extra: Record<string, string>, binDir = fake) =>
					spawnSync(
						join(PROJECT_ROOT, "crates", "wasm", "build-wasm.sh"),
						["pkg"],
						{
							encoding: "utf8",
							timeout: 5000,
							env: {
								...baseEnv,
								PATH: `${binDir}${delimiter}/usr/bin${delimiter}/bin`,
								...extra,
							},
						},
					);
				const bound = runWin({});
				expect(bound.status, bound.stderr).not.toBe(0);
				expect(
					String(bound.stderr),
					"drive-rooted paths with spaces bind through and reach the wasm-bindgen gate",
				).toContain("wasm-bindgen-cli missing");
				expect(String(bound.stderr)).not.toContain("must be absolute");
				const execs = readFileSync(execLog, "utf8");
				const shellRun = execs
					.split("\n")
					.find((line) => line.endsWith("rustc.exe"));
				expect(shellRun, "exec and PATH use the cygpath -u shell form").toBe(
					join(posixDir, "rustc.exe"),
				);
				expect(realpathSync(String(shellRun))).toBe(
					realpathSync(join(posixDir, "rustc.exe")),
				);
				expect(
					readFileSync(rustcLog, "utf8"),
					"cargo-visible RUSTC uses the verified cygpath -m drive form of the same file",
				).toContain(`RUSTC=${drive}/rustc.exe`);
				const backRun = runWin({ WIN_STYLE: "back" });
				expect(
					String(backRun.stderr),
					"backslash drive form of the same file binds identically",
				).toContain("wasm-bindgen-cli missing");
				expect(String(runWin({ WIN_STYLE: "driverel" }).stderr)).toContain(
					"drive-relative",
				);
				expect(String(runWin({ WIN_STYLE: "relative" }).stderr)).toContain(
					"path must be absolute, got tools/rustc.exe",
				);
				expect(String(runWin({ CYGPATH_FAIL: "1" }).stderr)).toContain(
					"cygpath could not convert",
				);
				expect(String(runWin({ CYGPATH_EMPTY: "1" }).stderr)).toContain(
					"returned no shell path",
				);
				expect(String(runWin({ CYGPATH_NONABS: "1" }).stderr)).toContain(
					"converted rustc path is not absolute",
				);
				expect(String(runWin({ CYGPATH_DRIFT: "1" }).stderr)).toContain(
					"does not identify the same file",
				);
				const toolFail = String(runWin({ TOOL_FAIL: "1" }).stderr);
				expect(toolFail).toContain("rustc at");
				expect(
					toolFail,
					"plausible --version output with a failing exit must not pass",
				).toContain("--version exited nonzero");
				const rustupFail = String(runWin({ RUSTUP_FAIL: "1" }).stderr);
				expect(rustupFail).toContain("rustup at");
				expect(
					rustupFail,
					"the rustup --version probe checks its own exit status too",
				).toContain("--version exited nonzero");
				expect(
					String(runWin({}, noCyg).stderr),
					"MSYS/Cygwin detection without cygpath fails closed",
				).toContain("need cygpath");
				const linuxRun = runWin({ UNAME_OUT: "Linux", WIN_STYLE: "posix" });
				expect(String(linuxRun.stderr)).toContain("wasm-bindgen-cli missing");
				expect(
					String(linuxRun.stderr),
					"POSIX shells never consult cygpath and keep current behavior",
				).not.toContain("cygpath");
			} finally {
				rmSync(root, { recursive: true, force: true });
			}
		},
	);

	it("normalizes Windows PATH keys and keeps POSIX environment exact", () => {
		expect(canonicalPathKey("win32")).toBe("Path");
		expect(canonicalPathKey("linux")).toBe("PATH");
		expect(() => normalizePathEnv({ Path: "a", PATH: "b" }, "win32")).toThrow(
			/conflicting PATH-like environment keys/,
		);
		const winEnv: Record<string, string> = { PATH: "C:\\z", Path: "C:\\z" };
		expect(normalizePathEnv(winEnv, "win32")).toBe("C:\\z");
		expect(winEnv).toEqual({ Path: "C:\\z" });
		const nixEnv: Record<string, string> = {
			Path: "/untouched",
			PATH: "/real",
		};
		expect(normalizePathEnv(nixEnv, "linux")).toBe("/real");
		expect(nixEnv).toEqual({ Path: "/untouched", PATH: "/real" });
	});

	it("pins rust-toolchain.toml to the release Rust toolchain", () => {
		const toolchainFile = join(PROJECT_ROOT, "rust-toolchain.toml");
		expect(existsSync(toolchainFile)).toBe(true);
		const channel = readFileSync(toolchainFile, "utf8").match(
			/^channel\s*=\s*"([^"]+)"/m,
		)?.[1];
		expect(channel).toBe(RELEASE_TOOLCHAIN.rust[0]);
	});

	it("fails closed for direct root release:npm publishing", () => {
		const releaseNpm = ROOT_PACKAGE_JSON.scripts?.["release:npm"];
		expect(releaseNpm).toBe(
			`node -e "console.error('Direct npm publishing is disabled. Use the GitHub Actions publish workflow from a successful release run.'); process.exit(1)"`,
		);
	});

	it("produces CI evidence artifacts for the command-record claims", () => {
		const workflow = parseWorkflow(TEST_WORKFLOW);
		const collector = workflow.jobs?.["release-evidence"];
		const expr = (inner: string) => `$${"{{"} ${inner} }}`;
		expect(collector?.needs).toEqual([
			"test",
			"macos-rust-checks",
			"windows-rust-checks",
			"c-api",
			"c-api-threads",
			"linux-rust-checks",
			"windows-forks",
			"wasm",
			"wasm-i686",
			"linux-old-distro-smoke",
			"package-consumers",
		]);
		expect(workflow.jobs?.["linux-old-distro-smoke"]?.needs).toEqual([
			"linux-glibc-floor-build",
		]);
		expect(collector?.if).toBe("always()");
		expect(collector?.steps?.[0]?.env).toEqual({
			JOB_RESULTS: expr("toJSON(needs.*.result)"),
		});
		expect(collector?.steps?.[0]?.run).toBe(
			`jq -e 'length > 0 and all(.[]; . == "success")' <<< "$JOB_RESULTS"`,
		);
		const records = `\${{ runner.temp }}/release-evidence/`;
		for (const [producer, name, path] of [
			["test", `release-evidence-native-gates-${expr("matrix.os")}`, records],
			[
				"macos-rust-checks",
				"release-evidence-native-gates-macos-rust",
				records,
			],
			[
				"windows-rust-checks",
				"release-evidence-native-gates-windows-rust",
				records,
			],
			[
				"package-consumers",
				`release-evidence-runtime-consumers-${expr("matrix.os")}-node${expr("matrix.node-version")}`,
				records,
			],
			["wasm", "release-evidence-wasm-gates", records],
			[
				"wasm",
				"release-evidence-wasm-interop",
				"tools/interop/interop-evidence-wasm.json",
			],
			[
				"release-evidence",
				"release-evidence-cross-platform",
				"cross-platform/",
			],
			[
				"release-evidence",
				"release-evidence-runtime-consumers",
				"runtime-consumers/",
			],
		] as const) {
			const step = workflow.jobs?.[producer]?.steps?.find(
				(step) =>
					String(step.uses).startsWith("actions/upload-artifact@") &&
					(step.with as { name?: string })?.name === name,
			);
			expect(step?.with).toMatchObject({ name, path });
		}
		for (const [producer, record, expectedIf] of [
			[
				"test",
				`"cargo-test-${expr("runner.os")}" -- cargo test --workspace`,
				"runner.os == 'Linux'",
			],
			[
				"macos-rust-checks",
				'"cargo-test-${{ runner.os }}" -- cargo test --workspace',
				undefined,
			],
			[
				"windows-rust-checks",
				'"cargo-test-${{ runner.os }}" -- cargo test --workspace',
				undefined,
			],
			["wasm", "test-wasm -- bun run test:wasm", undefined],
			[
				"wasm",
				"wasm-qpack -- bun test packages/webtransport/test/wasm/limits/wasm-qpack-options.test.ts",
				undefined,
			],
			[
				"wasm",
				"wasm-multi-session -- bun test packages/webtransport/test/wasm/client/wasm-multi-session.test.ts",
				undefined,
			],
			[
				"wasm",
				"wasm-0rtt -- bun test packages/webtransport/test/wasm/client/wasm-0rtt.test.ts",
				undefined,
			],
			[
				"wasm",
				"wasm-facade -- bun test packages/webtransport/test/wasm/facade/wasm-facade.test.ts packages/webtransport/test/wasm/facade/wasm-facade-options.test.ts",
				undefined,
			],
		] as const) {
			requiredStep(
				workflow.jobs?.[producer]?.steps ?? [],
				(step) =>
					commands(step.run).includes(
						`bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name ${record}`,
					),
				expectedIf,
			);
		}
	});

	const linuxRustCommands = [
		"cargo fmt --manifest-path crates/wasm/Cargo.toml --check",
		"cargo clippy --locked --manifest-path crates/wasm/Cargo.toml --all-targets -- -D warnings",
		"cargo test --manifest-path crates/wasm/Cargo.toml",
		"cargo test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport --features dangerous-configuration,self-signed,quinn",
		"cargo test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml",
		"cargo test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport-proto --features async",
		"cargo check --locked --manifest-path tools/fuzz/Cargo.toml --bins",
		"cargo clippy --locked --manifest-path crates/wasm/Cargo.toml --all-targets --all-features -- -D warnings",
		"cargo clippy --locked --manifest-path tools/fuzz/Cargo.toml --all-targets -- -D warnings",
		"cargo clippy --locked --manifest-path crates/wasm/Cargo.toml --lib --target wasm32-unknown-unknown -- -D warnings",
		"cargo clippy --locked --manifest-path tools/bench/mirror-send/fanout/Cargo.toml --all-targets -- -D warnings",
	] as const;

	const FORK_COMMANDS = [linuxRustCommands[3], linuxRustCommands[4]] as const;
	const CARGO_TEST_RECORD =
		'bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "cargo-test-${{ runner.os }}" -- cargo test --workspace';
	const MATRIX_CLIPPY =
		"cargo clippy --locked --workspace --all-targets -- -D warnings";

	const macosRustLane = {
		job: "macos-rust-checks",
		runsOn: "macos-latest",
		commands: [
			"cargo clippy --workspace --locked --all-targets -- -D warnings",
			...FORK_COMMANDS,
			CARGO_TEST_RECORD,
		],
		cacheKey: "cargo-macos-rust-checks-v1-",
	};
	const windowsRustLane = {
		job: "windows-rust-checks",
		runsOn: "windows-latest",
		commands: [
			"cargo clippy --workspace --locked --all-targets -- -D clippy::all -D warnings",
			CARGO_TEST_RECORD,
		],
		cacheKey: "cargo-test-v2-",
	};
	const rustLanes = [macosRustLane, windowsRustLane];
	type RustLane = (typeof rustLanes)[number];

	const linuxRustSuites = new Map<string, string>([
		[
			"wtransport-fork",
			"vendor/wtransport-fork/wtransport/tests/session_close.rs",
		],
		["quinn-proto-fork", "vendor/quinn-proto-fork/src/tests/mod.rs"],
		[
			"wtransport-proto-async",
			"vendor/wtransport-fork/wtransport-proto/src/frame/cancellation_tests.rs",
		],
		["wasm-crate", "crates/wasm/src/bridge_tests.rs"],
	]);

	const COLLECTOR_GATE_COMMAND =
		'jq -e \'length > 0 and all(.[]; . == "success")\' <<< "$JOB_RESULTS"';

	function isRecord(value: unknown): value is Record<string, unknown> {
		return typeof value === "object" && value !== null;
	}

	function mutatedTestWorkflow(
		mutate: (jobs: Record<string, Record<string, unknown>>) => void,
	): string {
		const document = parseWorkflow(TEST_WORKFLOW) as {
			jobs?: Record<string, Record<string, unknown>>;
		};
		const jobs = document.jobs;
		if (!jobs) throw new Error("Missing jobs in .github/workflows/test.yml");
		mutate(jobs);
		return JSON.stringify(document);
	}

	function linuxRustJob(jobs: Record<string, Record<string, unknown>>): {
		job: Record<string, unknown>;
		steps: Array<Record<string, unknown>>;
	} {
		const job = jobs["linux-rust-checks"];
		if (!job) {
			throw new Error(
				"Missing linux-rust-checks job in .github/workflows/test.yml",
			);
		}
		const steps = job["steps"];
		if (!Array.isArray(steps)) {
			throw new Error("linux-rust-checks job must define steps");
		}
		return { job, steps: steps as Array<Record<string, unknown>> };
	}

	function requireStepAt(
		steps: Array<Record<string, unknown>>,
		index: number,
		label: string,
	): Record<string, unknown> {
		const step = steps[index];
		if (!step) throw new Error(`Missing ${label} step in linux-rust-checks`);
		return step;
	}

	// The shared gate assertion for all nine Linux Rust commands. It runs on
	// the original workflow and on every mutated one, so command coverage,
	// unconditional blocking execution and error forgiveness are enforced for
	// every step, not only for the ones that back suite aliases.
	function requireLinuxRustChecks(document: string): void {
		const workflow = parseWorkflow(document);
		const jobs = workflow.jobs as
			| Record<string, Record<string, unknown>>
			| undefined;
		const job = jobs?.["linux-rust-checks"];
		if (!job) {
			throw new Error(
				"Missing linux-rust-checks job in .github/workflows/test.yml",
			);
		}
		if ("if" in job || job["continue-on-error"] === true) {
			throw new Error(
				"linux-rust-checks job must run unconditionally without error forgiveness",
			);
		}
		if (job["runs-on"] !== "ubuntu-24.04") {
			throw new Error("linux-rust-checks must run on ubuntu-24.04");
		}
		if (job["timeout-minutes"] !== 10) {
			throw new Error("linux-rust-checks must keep the 10-minute timeout");
		}
		const permissions = job["permissions"];
		if (
			!isRecord(permissions) ||
			Object.keys(permissions).length !== 1 ||
			permissions["contents"] !== "read"
		) {
			throw new Error(
				"linux-rust-checks must keep least-privilege contents read permissions",
			);
		}
		const defaults = job["defaults"];
		if (
			!isRecord(defaults) ||
			!isRecord(defaults["run"]) ||
			defaults["run"]["shell"] !== "bash"
		) {
			throw new Error(
				"linux-rust-checks must run through the reviewed bash default shell",
			);
		}
		const steps = job["steps"];
		if (!Array.isArray(steps)) {
			throw new Error("linux-rust-checks job must define steps");
		}
		const gateSteps = steps as Array<Record<string, unknown>>;
		for (const command of linuxRustCommands) {
			const matches = gateSteps.filter((step) => step.run === command);
			if (matches.length !== 1) {
				throw new Error(
					`Missing blocking command in test/linux-rust-checks: ${command}`,
				);
			}
			const step = matches[0];
			if (!step) {
				throw new Error(
					`Missing blocking command in test/linux-rust-checks: ${command}`,
				);
			}
			if ("if" in step || "continue-on-error" in step || "shell" in step) {
				throw new Error(
					`Command must stay an unconditional blocking step in test/linux-rust-checks: ${command}`,
				);
			}
		}
		if (
			gateSteps.filter((step) => typeof step.run === "string").length !==
			linuxRustCommands.length
		) {
			throw new Error(
				"linux-rust-checks must contain exactly the eleven Rust gate commands",
			);
		}
	}

	function requireCollectorGate(document: string): void {
		const workflow = parseWorkflow(document);
		const job = workflow.jobs?.["linux-rust-checks"];
		if (!job) {
			throw new Error(
				"Missing linux-rust-checks job in .github/workflows/test.yml",
			);
		}
		const collector = workflow.jobs?.["release-evidence"];
		if (!collector) {
			throw new Error(
				"Missing release-evidence collector job in .github/workflows/test.yml",
			);
		}
		const needs = collector.needs;
		if (!Array.isArray(needs) || !needs.includes("linux-rust-checks")) {
			throw new Error(
				"release-evidence collector must gate on linux-rust-checks",
			);
		}
		for (const { job } of rustLanes) {
			if (!needs.includes(job)) {
				throw new Error(`release-evidence collector must gate on ${job}`);
			}
		}
	}

	function rustJob(
		jobs: Record<string, Record<string, unknown>>,
		lane: RustLane,
	): {
		job: Record<string, unknown>;
		steps: Array<Record<string, unknown>>;
	} {
		const job = jobs[lane.job];
		if (!job) {
			throw new Error(`Missing ${lane.job} job in .github/workflows/test.yml`);
		}
		const steps = job["steps"];
		if (!Array.isArray(steps)) {
			throw new Error(`${lane.job} job must define steps`);
		}
		return { job, steps: steps as Array<Record<string, unknown>> };
	}

	function requireRustChecks(document: string, lane: RustLane): void {
		const workflow = parseWorkflow(document);
		const jobs = workflow.jobs as
			| Record<string, Record<string, unknown>>
			| undefined;
		const job = jobs?.[lane.job];
		if (!job) {
			throw new Error(`Missing ${lane.job} job in .github/workflows/test.yml`);
		}
		if ("if" in job || job["continue-on-error"] === true) {
			throw new Error(
				`${lane.job} job must run unconditionally without error forgiveness`,
			);
		}
		if (job["runs-on"] !== lane.runsOn) {
			throw new Error(`${lane.job} must run on ${lane.runsOn}`);
		}
		if (job["timeout-minutes"] !== 10) {
			throw new Error(`${lane.job} must bound the lane with 10 minutes`);
		}
		const permissions =
			typeof job["permissions"] === "object" && job["permissions"] !== null
				? (job["permissions"] as Record<string, unknown>)
				: {};
		if (
			Object.keys(permissions).length !== 1 ||
			permissions["contents"] !== "read"
		) {
			throw new Error(`${lane.job} permissions must be exactly contents: read`);
		}
		const env =
			typeof job["env"] === "object" && job["env"] !== null
				? (job["env"] as Record<string, unknown>)
				: {};
		if (env["WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN"] !== "1") {
			throw new Error(
				`${lane.job} must keep the matrix suppression environment`,
			);
		}
		const steps = Array.isArray(job["steps"])
			? (job["steps"] as Array<Record<string, unknown>>)
			: [];
		for (const command of lane.commands) {
			const step = steps.find((candidate) => candidate["run"] === command);
			if (!step) {
				throw new Error(
					`Missing blocking command in test/${lane.job}: ${command}`,
				);
			}
			if ("if" in step || step["continue-on-error"] === true) {
				throw new Error(
					`Command must stay an unconditional blocking step in test/${lane.job}: ${command}`,
				);
			}
		}
		const recordSteps = steps.filter((step) =>
			String(step["run"] ?? "").includes(
				'--name "cargo-test-${{ runner.os }}"',
			),
		);
		if (recordSteps.length !== 1) {
			throw new Error(`${lane.job} must record cargo-test-<os> exactly once`);
		}
		const checkout = steps.find((step) =>
			String(step["uses"] ?? "").startsWith(
				"actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
			),
		);
		const checkoutWith =
			checkout &&
			typeof checkout["with"] === "object" &&
			checkout["with"] !== null
				? (checkout["with"] as Record<string, unknown>)
				: {};
		if (
			checkoutWith["ref"] !== "${{ github.sha }}" ||
			checkoutWith["persist-credentials"] !== false
		) {
			throw new Error(
				`${lane.job} checkout must pin github.sha without credentials`,
			);
		}
		const toolchain = steps.find((step) =>
			String(step["uses"] ?? "").startsWith(
				"dtolnay/rust-toolchain@4cda84d5c5c54efe2404f9d843567869ab1699d4",
			),
		);
		const toolchainWith =
			toolchain &&
			typeof toolchain["with"] === "object" &&
			toolchain["with"] !== null
				? (toolchain["with"] as Record<string, unknown>)
				: {};
		if (
			toolchainWith["toolchain"] !== RELEASE_TOOLCHAIN.rust[0] ||
			toolchainWith["components"] !== "rustfmt, clippy"
		) {
			throw new Error(
				`${lane.job} toolchain must stay identical to the matrix`,
			);
		}
		const bun = steps.find((step) =>
			String(step["uses"] ?? "").startsWith("oven-sh/setup-bun@"),
		);
		const bunWith =
			bun && typeof bun["with"] === "object" && bun["with"] !== null
				? (bun["with"] as Record<string, unknown>)
				: {};
		if (bunWith["bun-version"] !== RELEASE_TOOLCHAIN.bun[0]) {
			throw new Error(
				`${lane.job} Bun version must stay identical to the matrix`,
			);
		}
		const cacheKeys = steps
			.map((step) =>
				step["with"] && typeof step["with"] === "object"
					? (step["with"] as Record<string, unknown>)
					: {},
			)
			.filter((entry) => typeof entry["key"] === "string")
			.map((entry) => String(entry["key"]));
		if (cacheKeys.length !== 1 || !cacheKeys[0]?.startsWith(lane.cacheKey)) {
			throw new Error(`${lane.job} cache key must start with ${lane.cacheKey}`);
		}
		const testSteps = (jobs?.["test"]?.["steps"] ?? []) as Array<
			Record<string, unknown>
		>;
		for (const [command, matrixCommand] of [
			[lane.commands[0], MATRIX_CLIPPY],
			[CARGO_TEST_RECORD, CARGO_TEST_RECORD],
		]) {
			const step = testSteps.find(
				(candidate) => candidate["run"] === matrixCommand,
			);
			if (step && step["if"] !== "runner.os == 'Linux'") {
				throw new Error(
					`Matrix duplicate of the ${lane.job} gate must run only on Linux in test: ${command}`,
				);
			}
		}
		if (
			FORK_COMMANDS.some((command) =>
				testSteps.some((candidate) => candidate["run"] === command),
			)
		) {
			throw new Error("Vendored fork suites must not run in the matrix");
		}
	}

	it("runs the eleven Linux Rust gates unconditionally in linux-rust-checks", () => {
		requireLinuxRustChecks(TEST_WORKFLOW);
		const jobs = parseWorkflow(TEST_WORKFLOW).jobs as Record<
			string,
			Record<string, unknown>
		>;
		const { steps } = linuxRustJob(jobs);
		const checkout = requiredStep(steps, (step) =>
			String(step.uses ?? "").startsWith("actions/checkout@"),
		);
		const checkoutStep = requireStepAt(steps, checkout, "checkout");
		expect(checkoutStep.uses).toBe(
			"actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
		);
		expect(TEST_WORKFLOW).toContain(
			"uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0\n        with:\n          persist-credentials: false",
		);
		expect(checkoutStep.with).toEqual({ "persist-credentials": false });
		const toolchain = requiredStep(steps, (step) =>
			String(step.uses ?? "").startsWith("dtolnay/rust-toolchain@"),
		);
		const toolchainStep = requireStepAt(steps, toolchain, "rust-toolchain");
		expect(toolchainStep.uses).toBe(
			"dtolnay/rust-toolchain@4cda84d5c5c54efe2404f9d843567869ab1699d4",
		);
		expect(toolchainStep.with).toEqual({
			toolchain: RELEASE_TOOLCHAIN.rust[0],
			components: "rustfmt, clippy",
			targets: "wasm32-unknown-unknown",
		});
		const cache = requiredStep(steps, (step) =>
			String(step.uses ?? "").startsWith("actions/cache@"),
		);
		const cacheStep = requireStepAt(steps, cache, "cache");
		expect(cacheStep.uses).toBe(
			"actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9",
		);
		expect(TEST_WORKFLOW).toContain(
			"uses: actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0",
		);
		const cacheWith = cacheStep.with;
		if (!isRecord(cacheWith)) {
			throw new Error(
				"linux-rust-checks cache step must configure key and paths",
			);
		}
		expect(cacheWith).not.toHaveProperty("restore-keys");
		expect(String(cacheWith["key"])).toBe(
			"cargo-rust-checks-v1-${{ hashFiles('**/Cargo.lock', 'rust-toolchain.toml', '.github/release-toolchain.json') }}",
		);
		const downloads = String(cacheWith["path"]);
		for (const path of [
			"~/.cargo/registry/index",
			"~/.cargo/registry/cache",
			"~/.cargo/git/db",
		]) {
			expect(downloads).toContain(path);
		}
		expect(downloads).not.toContain("target");
	});

	it("binds every moved suite to linux-rust-checks and keeps vendored suites on all OSes", () => {
		const rules = targets.filter((rule) =>
			Array.from(linuxRustSuites.values()).some((path) =>
				rule.match.test(path),
			),
		);
		const plans = executionManifest(
			linuxRustSuites,
			rules,
			() => TEST_WORKFLOW,
		);
		for (const suite of ["wtransport-fork", "quinn-proto-fork"]) {
			const jobs = plans.get(suite)?.map((row) => row.job);
			if (!jobs) throw new Error(`Missing execution plan for ${suite}`);
			expect(jobs).toEqual([
				"macos-rust-checks",
				"windows-forks",
				"linux-rust-checks",
			]);
		}
		// The async feature test only ever ran on Linux, so it is enforced
		// solely by the new dedicated Linux job now.
		const asyncJobs = plans
			.get("wtransport-proto-async")
			?.map((row) => row.job);
		if (!asyncJobs) {
			throw new Error("Missing execution plan for wtransport-proto-async");
		}
		expect(asyncJobs).toEqual(["linux-rust-checks"]);
		const wasmJobs = plans.get("wasm-crate")?.map((row) => row.job);
		if (!wasmJobs) throw new Error("Missing execution plan for wasm-crate");
		expect(wasmJobs).toEqual(["wasm-i686", "linux-rust-checks"]);
		// The vendored fork suites no longer appear in the main matrix at all:
		// macOS runs them in macos-rust-checks, Linux in linux-rust-checks and
		// Windows stays covered by windows-forks.
		const testSteps = parseWorkflow(TEST_WORKFLOW).jobs?.["test"]?.steps ?? [];
		expect(testSteps.some((step) => step.run === linuxRustCommands[3])).toBe(
			false,
		);
		expect(testSteps.some((step) => step.run === linuxRustCommands[4])).toBe(
			false,
		);
		expect(
			testSteps.find(
				(step) =>
					step.run ===
					"cargo clippy --locked --workspace --all-targets -- -D warnings",
			)?.if,
		).toBe("runner.os == 'Linux'");
		for (const { commands } of rustLanes)
			expect(testSteps.some((step) => step.run === commands[0])).toBe(false);
		expect(testSteps.find((step) => step.run === CARGO_TEST_RECORD)?.if).toBe(
			"runner.os == 'Linux'",
		);
		expect(
			testSteps.some((step) =>
				String(step.run ?? "").includes("wtransport-proto --features async"),
			),
		).toBe(false);
		const windowsSteps =
			parseWorkflow(TEST_WORKFLOW).jobs?.["windows-forks"]?.steps ?? [];
		expect(
			windowsSteps.filter(
				(step) =>
					step.run === linuxRustCommands[3] ||
					step.run === linuxRustCommands[4],
			).length,
		).toBe(2);
	});

	it.each(rustLanes)("runs its Rust gates unconditionally in $job", (lane) => {
		requireRustChecks(TEST_WORKFLOW, lane);
		requireCollectorGate(TEST_WORKFLOW);
		const jobs = parseWorkflow(TEST_WORKFLOW).jobs as Record<
			string,
			Record<string, unknown>
		>;
		const { steps } = rustJob(jobs, lane);
		const checkout = steps.find((step) =>
			String(step.uses ?? "").startsWith(
				"actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
			),
		);
		expect(checkout?.with).toEqual({
			ref: "${{ github.sha }}",
			"persist-credentials": false,
		});
	});

	it("restores in windows-rust-checks what windows-build-cache saved", () => {
		const jobs = parseWorkflow(TEST_WORKFLOW).jobs;
		const cache = (job: string) =>
			jobs?.[job]?.steps?.find((step) =>
				String(step.uses ?? "").startsWith("actions/cache@"),
			)?.with;
		expect(jobs?.["windows-rust-checks"]?.needs).toBe("windows-build-cache");
		expect(cache("windows-rust-checks")).toBeDefined();
		expect(cache("windows-rust-checks")).toEqual(cache("windows-build-cache"));
	});

	it("plans the macOS fork and workspace suites in macos-rust-checks", () => {
		const rules = targets.filter((rule) => rule.job === macosRustLane.job);
		const plans = executionManifest(
			new Map([
				[
					"wtransport-fork-suite",
					"vendor/wtransport-fork/wtransport/tests/session_close.rs",
				],
				["quinn-proto-fork-suite", "vendor/quinn-proto-fork/src/tests/mod.rs"],
				[
					"reference-crate",
					"crates/reference/src/load_client/deadline_tests.rs",
				],
			]),
			rules,
			() => TEST_WORKFLOW,
		);
		expect(plans.get("reference-crate")?.map((row) => row.command)).toEqual([
			CARGO_TEST_RECORD,
		]);
		expect(
			plans.get("wtransport-fork-suite")?.map((row) => row.command),
		).toEqual([FORK_COMMANDS[0]]);
		expect(
			plans.get("quinn-proto-fork-suite")?.map((row) => row.command),
		).toEqual([FORK_COMMANDS[1]]);
	});

	it.each(rustLanes)("fails closed when the $job gate drifts", (lane) => {
		requireRustChecks(TEST_WORKFLOW, lane);
		const dropStep = (command: string): string =>
			mutatedTestWorkflow((jobs) => {
				const { job, steps } = rustJob(jobs, lane);
				job["steps"] = steps.filter((step) => step.run !== command);
			});
		const driftStep = (
			find: string,
			mutateStep: (step: Record<string, unknown>) => void,
		): string =>
			mutatedTestWorkflow((jobs) => {
				const { steps } = rustJob(jobs, lane);
				const step = steps.find((candidate) => candidate.run === find);
				if (!step) throw new Error(`Missing step for command: ${find}`);
				mutateStep(step);
			});
		const mutateJob = (
			mutateJob: (job: Record<string, unknown>) => void,
		): string =>
			mutatedTestWorkflow((jobs) => mutateJob(rustJob(jobs, lane).job));
		for (const command of lane.commands) {
			expect(() => requireRustChecks(dropStep(command), lane)).toThrow(
				`Missing blocking command in test/${lane.job}: ${command}`,
			);
			expect(() =>
				requireRustChecks(
					driftStep(command, (step) => {
						step["if"] = "always()";
					}),
					lane,
				),
			).toThrow(
				`Command must stay an unconditional blocking step in test/${lane.job}: ${command}`,
			);
			expect(() =>
				requireRustChecks(
					driftStep(command, (step) => {
						step["continue-on-error"] = true;
					}),
					lane,
				),
			).toThrow(
				`Command must stay an unconditional blocking step in test/${lane.job}: ${command}`,
			);
		}
		expect(() =>
			requireRustChecks(
				mutateJob((job) => {
					job["if"] = "github.event_name == 'push'";
				}),
				lane,
			),
		).toThrow(
			`${lane.job} job must run unconditionally without error forgiveness`,
		);
		expect(() =>
			requireRustChecks(
				mutateJob((job) => {
					job["continue-on-error"] = true;
				}),
				lane,
			),
		).toThrow(
			`${lane.job} job must run unconditionally without error forgiveness`,
		);
		expect(() =>
			requireRustChecks(
				mutateJob((job) => {
					job["runs-on"] = "ubuntu-24.04";
				}),
				lane,
			),
		).toThrow(`${lane.job} must run on ${lane.runsOn}`);
		expect(() =>
			requireRustChecks(
				mutateJob((job) => {
					job["env"] = {};
				}),
				lane,
			),
		).toThrow(`${lane.job} must keep the matrix suppression environment`);
		expect(() =>
			requireRustChecks(
				mutateJob((job) => {
					const steps = Array.isArray(job["steps"])
						? (job["steps"] as Array<Record<string, unknown>>)
						: [];
					const record = steps.find((step) =>
						String(step.run ?? "").includes(
							'--name "cargo-test-${{ runner.os }}"',
						),
					);
					if (!record) throw new Error("Missing cargo-test record step");
					job["steps"] = [...steps, { ...record }];
				}),
				lane,
			),
		).toThrow(`${lane.job} must record cargo-test-<os> exactly once`);
		expect(() =>
			requireRustChecks(
				mutatedTestWorkflow((jobs) => {
					const testJob = jobs["test"];
					const testSteps: Array<Record<string, unknown>> =
						testJob && Array.isArray(testJob["steps"])
							? (testJob["steps"] as Array<Record<string, unknown>>)
							: [];
					const clippy = testSteps.find(
						(step) =>
							step.run ===
							"cargo clippy --locked --workspace --all-targets -- -D warnings",
					);
					if (!clippy) throw new Error("Missing matrix clippy step");
					delete clippy["if"];
				}),
				lane,
			),
		).toThrow("must run only on Linux in test");
		expect(() =>
			requireRustChecks(
				mutatedTestWorkflow((jobs) => {
					const testJob = jobs["test"];
					const testSteps: Array<Record<string, unknown>> =
						testJob && Array.isArray(testJob["steps"])
							? (testJob["steps"] as Array<Record<string, unknown>>)
							: [];
					testSteps.push({
						name: "cargo test (vendored quinn-proto fork)",
						run: FORK_COMMANDS[1],
					});
				}),
				lane,
			),
		).toThrow("Vendored fork suites must not run in the matrix");
		expect(() =>
			requireRustChecks(
				mutatedTestWorkflow((jobs) => {
					const { steps } = rustJob(jobs, lane);
					const step = steps.find((candidate) =>
						String(candidate.uses ?? "").startsWith("oven-sh/setup-bun@"),
					);
					if (!step) throw new Error("Missing Bun setup step");
					step["with"] = {
						...(step["with"] as object),
						"bun-version": "1.3.14",
					};
				}),
				lane,
			),
		).toThrow("Bun version must stay identical");
		expect(() =>
			requireRustChecks(
				mutatedTestWorkflow((jobs) => {
					const { steps } = rustJob(jobs, lane);
					const step = steps.find((candidate) =>
						String(candidate.uses ?? "").startsWith("actions/cache@"),
					);
					if (!step) throw new Error("Missing cache step");
					step["with"] = {
						...(step["with"] as object),
						key: "cargo-other-${{ runner.os }}",
					};
				}),
				lane,
			),
		).toThrow("cache key must start with");
		expect(() =>
			requireCollectorGate(
				mutatedTestWorkflow((jobs) => {
					const collector = jobs["release-evidence"];
					if (!collector) {
						throw new Error("Missing release-evidence collector job");
					}
					collector["needs"] = (collector["needs"] as string[]).filter(
						(need) => need !== lane.job,
					);
				}),
			),
		).toThrow(`collector must gate on ${lane.job}`);
	});

	it("fails closed when the linux-rust-checks gate drifts", () => {
		requireLinuxRustChecks(TEST_WORKFLOW);
		requireCollectorGate(TEST_WORKFLOW);
		const dropStep = (command: string): string =>
			mutatedTestWorkflow((jobs) => {
				const { job, steps } = linuxRustJob(jobs);
				job["steps"] = steps.filter((step) => step.run !== command);
			});
		const driftStep = (
			find: string,
			mutateStep: (step: Record<string, unknown>) => void,
		): string =>
			mutatedTestWorkflow((jobs) => {
				const { steps } = linuxRustJob(jobs);
				const step = steps.find((candidate) => candidate.run === find);
				if (!step) throw new Error(`Missing step for command: ${find}`);
				mutateStep(step);
			});
		const mutateJob = (
			mutateJob: (job: Record<string, unknown>) => void,
		): string =>
			mutatedTestWorkflow((jobs) => mutateJob(linuxRustJob(jobs).job));
		for (const command of linuxRustCommands) {
			expect(() => requireLinuxRustChecks(dropStep(command))).toThrow(
				`Missing blocking command in test/linux-rust-checks: ${command}`,
			);
			expect(() =>
				requireLinuxRustChecks(
					driftStep(command, (step) => {
						step["if"] = "always()";
					}),
				),
			).toThrow(
				`Command must stay an unconditional blocking step in test/linux-rust-checks: ${command}`,
			);
			expect(() =>
				requireLinuxRustChecks(
					driftStep(command, (step) => {
						step["continue-on-error"] = true;
					}),
				),
			).toThrow(
				`Command must stay an unconditional blocking step in test/linux-rust-checks: ${command}`,
			);
		}
		expect(() =>
			requireLinuxRustChecks(
				mutatedTestWorkflow((jobs) => {
					delete jobs["linux-rust-checks"];
				}),
			),
		).toThrow("Missing linux-rust-checks job in .github/workflows/test.yml");
		expect(() =>
			requireLinuxRustChecks(
				mutateJob((job) => {
					job["continue-on-error"] = true;
				}),
			),
		).toThrow(
			"linux-rust-checks job must run unconditionally without error forgiveness",
		);
		expect(() =>
			requireLinuxRustChecks(
				mutateJob((job) => {
					job["if"] = "always()";
				}),
			),
		).toThrow(
			"linux-rust-checks job must run unconditionally without error forgiveness",
		);
		// Feature drift: a renamed feature flag would silently stop covering async.
		expect(() =>
			requireLinuxRustChecks(
				driftStep(linuxRustCommands[5], (step) => {
					step.run = String(step.run).replace(
						"--features async",
						"--features sync",
					);
				}),
			),
		).toThrow(
			`Missing blocking command in test/linux-rust-checks: ${linuxRustCommands[5]}`,
		);
		// Flag drift: dropping --locked would check fuzz against an unpinned graph.
		expect(() =>
			requireLinuxRustChecks(
				driftStep(linuxRustCommands[4], (step) => {
					step.run = String(step.run).replace("--locked ", "");
				}),
			),
		).toThrow(
			`Missing blocking command in test/linux-rust-checks: ${linuxRustCommands[4]}`,
		);

		// The real execution manifest keeps enforcing the suite-bound commands.
		const rustRules = targets.filter(
			(rule) => rule.job === "linux-rust-checks",
		);
		const execute = (document: string) =>
			executionManifest(linuxRustSuites, rustRules, () => document);
		execute(TEST_WORKFLOW);
		const missingJob = mutatedTestWorkflow((jobs) => {
			delete jobs["linux-rust-checks"];
		});
		expect(() => execute(missingJob)).toThrow(
			"Missing blocking execution in test/linux-rust-checks",
		);
		expect(() => execute(dropStep(linuxRustCommands[2]))).toThrow(
			`Missing blocking execution in test/linux-rust-checks: ${linuxRustCommands[2]}`,
		);
		expect(() => execute(dropStep(linuxRustCommands[5]))).toThrow(
			`Missing blocking execution in test/linux-rust-checks: ${linuxRustCommands[5]}`,
		);
		expect(() =>
			execute(
				driftStep(linuxRustCommands[5], (step) => {
					step["continue-on-error"] = true;
				}),
			),
		).toThrow(
			`Missing blocking execution in test/linux-rust-checks: ${linuxRustCommands[5]}`,
		);
		expect(() =>
			execute(
				mutateJob((job) => {
					job["continue-on-error"] = true;
				}),
			),
		).toThrow("Missing blocking execution in test/linux-rust-checks");
		expect(() => requireCollectorGate(missingJob)).toThrow(
			"Missing linux-rust-checks job in .github/workflows/test.yml",
		);
		expect(() =>
			requireCollectorGate(
				mutatedTestWorkflow((jobs) => {
					const collector = jobs["release-evidence"];
					if (!collector) {
						throw new Error("Missing release-evidence collector job");
					}
					const needs = collector["needs"];
					if (!Array.isArray(needs)) {
						throw new Error("release-evidence collector needs must be a list");
					}
					collector["needs"] = needs.filter(
						(name) => name !== "linux-rust-checks",
					);
				}),
			),
		).toThrow("release-evidence collector must gate on linux-rust-checks");
	});

	it("rejects failure, cancelled and skipped lanes in the real collector gate", () => {
		requireCollectorGate(TEST_WORKFLOW);
		const collector = parseWorkflow(TEST_WORKFLOW).jobs?.["release-evidence"];
		if (!collector) {
			throw new Error(
				"Missing release-evidence collector job in .github/workflows/test.yml",
			);
		}
		expect(collector.if).toBe("always()");
		const gateStep = collector.steps?.[0];
		if (!gateStep) {
			throw new Error("Missing collector gate step in release-evidence");
		}
		expect(gateStep["name"]).toBe(
			"Require successful matrix and compatibility checks",
		);
		expect(gateStep.env).toEqual({
			JOB_RESULTS: "${{ toJSON(needs.*.result) }}",
		});
		// Never execute arbitrary YAML-authored shell: only the exact fixed
		// reviewed command may reach bash.
		const script = gateStep.run;
		if (typeof script !== "string" || script !== COLLECTOR_GATE_COMMAND) {
			throw new Error(
				"collector gate command drifted from the fixed reviewed command",
			);
		}
		const cases: Array<[string, number]> = [
			['["success", "success"]', 0],
			['["success", "failure"]', 1],
			['["success", "cancelled"]', 1],
			['["success", "skipped"]', 1],
			["[]", 1],
		];
		const canRun = existsSync("/bin/bash") && Bun.which("jq") !== null;
		if (process.platform === "linux" && !canRun) {
			throw new Error(
				"Linux CI must be able to run the fixed collector gate command with jq",
			);
		}
		if (!canRun) {
			// No /bin/bash or jq (Windows): the exact command and its jq
			// dependency are still asserted above; execution is Linux/macOS.
			expect(process.platform).toBe("win32");
			return;
		}
		for (const [results, expected] of cases) {
			const run = spawnSync("/bin/bash", ["-c", script], {
				env: { ...process.env, JOB_RESULTS: results },
				encoding: "utf8",
				timeout: 10_000,
			});
			expect(run.error).toBeUndefined();
			expect(run.status).toBe(expected);
		}
	});

	it("publishes pre-release versions to the next dist-tag only", () => {
		const steps = parseWorkflow(PUBLISH_WORKFLOW).jobs?.publish?.steps ?? [];
		const stamp = requiredStep(steps, (step) =>
			commands(step.run).includes(
				'STAMPED="$(bun scripts/stamp-version-from-tag.ts "$RELEASE_TAG" --check)"',
			),
		);
		const stage = requiredStep(steps, (step) => step.id === "stage");
		expect(stamp).toBeLessThan(stage);
		const run = commands(steps[stage]?.run);
		const choose = run.indexOf(
			`DIST_TAG="$(jq -er 'if (.packageVersion | contains("-")) then "next" else "latest" end' "$RUNNER_TEMP/npm-publish-input/candidate-identity.json")"`,
		);
		expect(choose).toBeGreaterThanOrEqual(0);
		expect(
			run.findIndex(
				(line) =>
					line.startsWith("npm stage publish ") &&
					line.includes('--tag "$DIST_TAG"'),
			),
		).toBeGreaterThan(choose);
		const untagged = runPolicy(
			mutatePublishWorkflow(
				'--provenance --tag "$DIST_TAG" --registry',
				"--provenance --registry",
			),
			"publish.yml",
		);
		expect(untagged.status).toBe(1);
		expect(untagged.stderr).toContain('publish must pass --tag "$DIST_TAG"');
		const alwaysLatest = runPolicy(
			PUBLISH_WORKFLOW.replaceAll('then "next" else', 'then "latest" else'),
			"publish.yml",
		);
		expect(alwaysLatest.status).toBe(1);
		expect(alwaysLatest.stderr).toContain(
			'publish must pass --tag "$DIST_TAG"',
		);
	});

	it("stages the npm version for maintainer approval and never publishes it directly", () => {
		const job = parseWorkflow(PUBLISH_WORKFLOW).jobs?.publish;
		expect(job).toMatchObject({
			outputs: { stage_id: `\${{ steps.stage.outputs.stage_id }}` },
		});
		const steps = job?.steps ?? [];
		const node = requiredStep(steps, (step) =>
			String(step.uses).startsWith("actions/setup-node@"),
		);
		expect(steps[node]?.with).toMatchObject({ "node-version": "22.23.1" });
		const npm = requiredStep(
			steps,
			(step) => step.run === "npm install --global npm@11.18.0",
		);
		const stage = requiredStep(steps, (step) => step.id === "stage");
		expect(node).toBeLessThan(npm);
		expect(npm).toBeLessThan(stage);
		const run = commands(steps[stage]?.run);
		const publish = run.indexOf(
			'npm stage publish "$TARBALL" --ignore-scripts --access public --provenance --tag "$DIST_TAG" --registry=https://registry.npmjs.org/ --json > "$RUNNER_TEMP/npm-stage-publish.json"',
		);
		expect(publish).toBeGreaterThanOrEqual(0);
		const missing = run.indexOf('if [ -z "$STAGE_ID" ]; then');
		expect(missing).toBeGreaterThan(publish);
		const end = run.indexOf("fi", missing);
		expect(run.slice(missing, end)).toContain("exit 1");
		expect(
			run.indexOf('echo "stage_id=$STAGE_ID" >> "$GITHUB_OUTPUT"'),
		).toBeGreaterThan(end);
		expect(run.at(-2)).toContain("npm stage approve $STAGE_ID");
		expect(run.at(-1)).toBe('} >> "$GITHUB_STEP_SUMMARY"');
		expect(runPolicy(PUBLISH_WORKFLOW, "publish.yml").status).toBe(0);
		// A direct publish is refused even with provenance and the dist-tag.
		const direct = runPolicy(
			mutatePublishWorkflow(
				'npm stage publish "$TARBALL" --ignore-scripts',
				'npm publish "$TARBALL" --ignore-scripts',
			),
			"publish.yml",
		);
		expect(direct.status).toBe(1);
		expect(direct.stderr).toContain(
			"npm publishing must stage the version (npm stage publish)",
		);
		// A dry run whose flag is flipped back off is a real publish: refused.
		const flipped = runPolicy(
			mutatePublishWorkflow(
				'npm stage publish "$TARBALL" --dry-run',
				'npm publish "$TARBALL" --dry-run --no-dry-run',
			),
			"publish.yml",
		);
		expect(flipped.status).toBe(1);
		expect(flipped.stderr).toContain(
			"npm publishing must stage the version (npm stage publish)",
		);
		// So is a staged dry run flipped off, and options before `publish`.
		for (const replacement of [
			'npm stage publish "$TARBALL" --dry-run --no-dry-run',
			'npm --silent publish "$TARBALL" --dry-run',
			'npm --loglevel warn publish "$TARBALL" --dry-run',
		]) {
			const sneaky = runPolicy(
				mutatePublishWorkflow(
					'npm stage publish "$TARBALL" --dry-run',
					replacement,
				),
				"publish.yml",
			);
			expect(sneaky.status).toBe(1);
		}
		// Reviewed (s2): flags that npm reads last, `--provenance false`, a
		// publish split across a shell continuation, and shell indirection are
		// all refused.
		for (const [search, replacement] of [
			[
				'--provenance --tag "$DIST_TAG"',
				'--provenance false --tag "$DIST_TAG"',
			],
			[
				'--provenance --tag "$DIST_TAG" --registry',
				'--provenance --tag "$DIST_TAG" --tag latest --registry',
			],
			[
				'npm stage publish "$TARBALL" --dry-run',
				'npm \\\n          publish "$TARBALL" --dry-run',
			],
			[
				'npm stage publish "$TARBALL" --dry-run',
				'eval "npm publish $TARBALL" #',
			],
			['npm stage publish "$TARBALL" --dry-run', 'bash -c "npm publish" #'],
		] as const) {
			const variant = runPolicy(
				mutatePublishWorkflow(search, replacement),
				"publish.yml",
			);
			expect(variant.status).toBe(1);
		}
		// Reviewed (s3): quote-split words and a second job that publishes
		// through a line continuation are refused.
		for (const replacement of [
			'npm p""ublish "$TARBALL" --dry-run',
			"npm pub'l'ish \"$TARBALL\" --dry-run",
			'n\\pm stage publish "$TARBALL" --dry-run --tag latest',
		]) {
			const quoted = runPolicy(
				mutatePublishWorkflow(
					'npm stage publish "$TARBALL" --dry-run',
					replacement,
				),
				"publish.yml",
			);
			expect(quoted.status).toBe(1);
		}
		const secondJob = runPolicy(
			`${PUBLISH_WORKFLOW.trimEnd()}
  sneaky:
    runs-on: ubuntu-24.04
    permissions:
      contents: read
      id-token: write
    steps:
      - name: Publish elsewhere
        run: |
          npm \\
            publish "$TARBALL" --provenance --tag "$DIST_TAG"
`,
			"publish.yml",
		);
		expect(secondJob.status).toBe(1);
		// Reviewed (s4): an echo with a chained command is not prose.
		const chained = runPolicy(
			mutatePublishWorkflow(
				'npm stage publish "$TARBALL" --dry-run',
				'echo "publishing"; npm publish "$TARBALL" --dry-run',
			),
			"publish.yml",
		);
		expect(chained.status).toBe(1);
		// Prose that merely mentions publish.yml is not a publish command.
		expect(runPolicy(SUPPLY_CHAIN_WORKFLOW, "supply-chain.yml").status).toBe(0);
		// A staged publish without provenance is refused too.
		const unproven = runPolicy(
			mutatePublishWorkflow(
				"--access public --provenance --tag",
				"--access public --tag",
			),
			"publish.yml",
		);
		expect(unproven.status).toBe(1);
	});

	it("gates stable releases on the promoted evidence record", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
		const steps = (workflow.jobs?.release?.steps ?? []) as Array<
			Record<string, unknown>
		>;
		const gateIndex = steps.findIndex(
			(step) => step.name === "GA evidence gate (stable tags)",
		);
		const createIndex = steps.findIndex(
			(step) => step.name === "Create release",
		);
		expect(gateIndex).toBeGreaterThan(-1);
		expect(gateIndex).toBeLessThan(createIndex);
		const gate = steps[gateIndex] as { if?: string; run?: string };
		expect(gate.if).toBe(`\${{ !contains(github.ref_name, '-') }}`);
		expect(gate).toMatchObject({ env: { GA_TAG: `\${{ github.ref_name }}` } });
		expect(gate).not.toHaveProperty("continue-on-error");
		expect(commands(gate.run)[0]).toBe("set -euo pipefail");
		expect(commands(gate.run).slice(-2)).toEqual([
			'bun "$RUNNER_TEMP/evidence-record/scripts/release-evidence.ts" verify \\',
			'--root "$RUNNER_TEMP/evidence-record" --ga-tag "$GA_TAG" --require-ready',
		]);
		const verifyWorkflow = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "release-evidence-verify.yml"),
			"utf8",
		);
		const verify = parseWorkflow(verifyWorkflow);
		expect(verify.on?.schedule).toEqual([{ cron: "17 5 * * *" }]);
		const checks = verify.jobs?.verify?.steps ?? [];
		const index = requiredStep(checks, (step) =>
			commands(step.run).includes(
				"bun scripts/release-evidence.ts verify --require-ready",
			),
		);
		expect(
			commands(checks[index]?.run).slice(0, 6),
			"R5E18 unbound status must be validated before skipping verification",
		).toEqual([
			"set -euo pipefail",
			"bun scripts/check-doc-truth.ts",
			`if [ "$(jq -r '.candidate.commit' docs/release-evidence-manifest.json)" = "null" ]; then`,
			'echo "No candidate is bound; nothing to verify."',
			"exit 0",
			"fi",
		]);
		expect(commands(checks[index]?.run).slice(-5)).toEqual([
			`if [ "$(jq -r '.candidate.readiness' docs/release-status.json)" = "ready" ]; then`,
			"bun scripts/release-evidence.ts verify --require-ready",
			"else",
			"bun scripts/release-evidence.ts verify --integrity-only",
			"fi",
		]);
	});

	it("has CI producers for the fault-matrix and supply-chain claims", () => {
		const test = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "test.yml"),
			"utf8",
		);
		const faultSteps = parseWorkflow(test).jobs?.["fault-matrix"]?.steps ?? [];
		const faultRun = requiredStep(
			faultSteps,
			(step) =>
				step.run ===
				"cd tools/interop && bun run playwright test -c playwright.fault.config.ts",
		);
		expect(faultSteps[faultRun]?.env).toMatchObject({
			INTEROP_EVIDENCE: "1",
			WT_FAULT_EVIDENCE_PATH: `\${{ runner.temp }}/fault-evidence/fault-matrix.json`,
		});
		const validation = faultSteps.findIndex(
			(step) => step.id === "validate_fault",
		);
		const upload = faultSteps.findIndex(
			(step) => step.name === "Upload fault-matrix evidence",
		);
		expect(validation).toBeGreaterThan(faultRun);
		expect(faultSteps[validation]?.if, "fault verifier always executes").toBe(
			"always()",
		);
		expect(
			faultSteps[validation],
			"fault verifier must block",
		).not.toHaveProperty("continue-on-error");
		expect(faultSteps[upload], "fault upload must block").not.toHaveProperty(
			"continue-on-error",
		);
		expect(
			commands(faultSteps[validation]?.run),
			"collect both validated reports",
		).toEqual([
			"cd tools/interop",
			"bun run verify-evidence.ts --interop fault-matrix-report.json",
			"bun ../../scripts/release-evidence.ts scan --schema playwright-report --input fault-matrix-report.json",
			'bun ../../scripts/release-evidence.ts scan --schema fault-matrix-evidence --input "$RUNNER_TEMP/fault-evidence/fault-matrix.json"',
			'cp fault-matrix-report.json "$RUNNER_TEMP/fault-evidence/"',
		]);
		expect(faultSteps[upload]?.with).toMatchObject({
			name: "release-evidence-fault-matrix",
		});
		expect(String(faultSteps[upload]?.uses)).toStartWith(
			"actions/upload-artifact@",
		);
		expect(upload).toBeGreaterThan(validation);
		expect(faultSteps[upload]?.if).toBe(
			"success() && steps.validate_fault.outcome == 'success'",
		);
		const artifact = faultSteps[upload]?.with as {
			path: string;
			"if-no-files-found": string;
		};
		const checkedPaths = artifact.path.trim().split("\n");
		const directory = "$" + "{{ runner.temp }}/fault-evidence/";
		expect(checkedPaths).toEqual([
			directory + "fault-matrix.json",
			directory + "fault-matrix-report.json",
		]);
		expect(artifact["if-no-files-found"]).toBe("error");
		const faultConfig = readFileSync(
			join(PROJECT_ROOT, "tools", "interop", "playwright.fault.config.ts"),
			"utf8",
		);
		expect(faultConfig.replace(/\s+/g, " ")).toContain(
			'reporter: process.env.INTEROP_EVIDENCE === "1" ? [ ["list"], ["json", { outputFile: "fault-matrix-report.json" }], [ "./evidence-sanitizer.ts", { outputFile: "fault-matrix-report.json" }, ], ]',
		);
		const supply = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "supply-chain.yml"),
			"utf8",
		);
		const workflow = parseWorkflow(supply);
		expect(Object.keys(workflow.on ?? {})).toEqual(["workflow_dispatch"]);
		expect((workflow as { permissions?: unknown }).permissions).toEqual({});
		const job = workflow.jobs?.["audit-signatures"];
		expect(job?.if).toBe("startsWith(github.ref, 'refs/tags/v')");
		expect((job as { permissions?: unknown })?.permissions).toEqual({
			contents: "read",
		});
		// Inspect parsed strings before JSON encoding can escape whitespace.
		const inspect = (value: unknown): void => {
			if (typeof value === "string") {
				expect(value, "supply chain has no secret access").not.toMatch(
					/\bsecrets\b|id-token/i,
				);
			} else if (value && typeof value === "object") {
				for (const [key, child] of Object.entries(value)) {
					inspect(key);
					inspect(child);
				}
			}
		};
		inspect(workflow);
		const steps = job?.steps ?? [];
		const version = requiredStep(
			steps,
			(step) =>
				step.id === "version" &&
				commands(step.run).includes(
					'VERSION="$(bun scripts/stamp-version-from-tag.ts "$GITHUB_REF_NAME" --check)"',
				),
		);
		const refuse = requiredStep(
			steps,
			(step) => step.name === "Refuse until the version is live on npm",
		);
		expect(refuse).toBeGreaterThan(version);
		const live = commands(steps[refuse]?.run);
		expect(live.slice(-4)).toEqual([
			'if [ "$LIVE" != "$VERSION" ]; then',
			expect.stringContaining("is not live on npm yet"),
			"exit 1",
			"fi",
		]);
		expect(live.slice(0, -4), "use the live npm version").toEqual([
			"set -euo pipefail",
			'LIVE="$(npm view "@webtransport-bun/webtransport@$VERSION" version --registry=https://registry.npmjs.org/ 2>/dev/null || true)"',
		]);
		const audit = requiredStep(
			steps,
			(step) =>
				step.name === "Install the published version and audit its signatures",
		);
		expect(audit).toBeGreaterThan(refuse);
		for (const index of [refuse, audit])
			expect(steps[index]?.env).toMatchObject({
				VERSION: `\${{ steps.version.outputs.version }}`,
			});
		const record =
			'bun "$GITHUB_WORKSPACE/scripts/record-command.ts" --out "$RUNNER_TEMP/release-evidence" \\';
		expect(commands(steps[audit]?.run).slice(-6)).toEqual([
			record,
			"--name npm-install-published -- \\",
			'npm install --ignore-scripts --save-exact "@webtransport-bun/webtransport@$VERSION"',
			record,
			"--name npm-audit-signatures -- \\",
			"npm audit signatures",
		]);
		const supplyUpload = steps.findIndex((step) =>
			String(step.uses).startsWith("actions/upload-artifact@"),
		);
		expect(supplyUpload).toBeGreaterThan(audit);
		expect(steps[supplyUpload]?.if, "supply-chain upload must run").toBe(
			"always()",
		);
		expect(steps[supplyUpload], "supply upload must block").not.toHaveProperty(
			"continue-on-error",
		);
		expect(
			steps[supplyUpload]?.with,
			"missing supply records must fail",
		).toMatchObject({ "if-no-files-found": "error" });
		expect(steps[supplyUpload]?.with).toMatchObject({
			name: "release-evidence-supply-chain",
			path: `\${{ runner.temp }}/release-evidence/`,
		});
	});

	it("justifies contents: write only for an executed release-evidence upload", () => {
		const job = (command: string) => `
jobs:
  evidence:
    runs-on: ubuntu-latest
    permissions:
      contents: write
    steps:
      - uses: actions/checkout@${PIN}
      - run: ${command}
`;
		const upload = runPolicy(
			job("bun scripts/release-evidence.ts upload --tag v1.0.0-rc.2 --execute"),
		);
		expect(upload.status, upload.stderr).toBe(0);
		for (const command of [
			"bun scripts/release-evidence.ts upload --tag v1.0.0-rc.2",
			"bun scripts/release-evidence.ts verify",
		]) {
			const result = runPolicy(job(command));
			expect(result.status).toBe(1);
			expect(result.stderr).toContain("contents: write is not justified");
		}
	});

	it("attaches release-candidate evidence after the release without blocking it", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
		const evidence = workflow.jobs?.["evidence-assets"] as
			| {
					needs?: unknown;
					if?: string;
					permissions?: Record<string, string>;
			  }
			| undefined;
		expect(evidence).toBeDefined();
		expect(evidence, "attachment remains advisory").toMatchObject({
			"continue-on-error": true,
		});
		// distributed-scale only supplies the advisory campaign outcome.
		expect(evidence?.needs).toEqual(["release", "distributed-scale"]);
		expect(evidence?.if).toBe(
			"startsWith(github.ref, 'refs/tags/v') && contains(github.ref_name, '-')",
		);
		expect(evidence?.permissions).toEqual({
			actions: "read",
			contents: "write",
		});
		const release = workflow.jobs?.release?.steps ?? [];
		const create = requiredStep(
			release,
			(step) => step.name === "Create release",
		);
		expect(release[create]?.with).toMatchObject({
			prerelease: `\${{ contains(github.ref_name, '-') }}`,
		});
		const steps = workflow.jobs?.["evidence-assets"]?.steps ?? [];
		const collect = requiredStep(steps, (step) =>
			commands(step.run).includes("bun scripts/release-evidence.ts fetch \\"),
		);
		const fetch = commands(steps[collect]?.run);
		const start = fetch.indexOf("bun scripts/release-evidence.ts fetch \\");
		expect(fetch.slice(start + 1, start + 4)).toEqual([
			'--fragment "$FRAGMENT" --commit "$CANDIDATE_COMMIT" --tag "$RELEASE_TAG" \\',
			'--repo "$GITHUB_REPOSITORY" --workflow release --run "$RUN_ID" \\',
			'--out-dir "$OUT" --repo-root "$GITHUB_WORKSPACE" --redact-host-paths "$@"',
		]);
		expect(fetch).toContain(
			'echo "EVIDENCE_FRAGMENT=$FRAGMENT" >> "$GITHUB_ENV"',
		);
		expect(steps.flatMap((step) => commands(step.run)).join(" ")).not.toMatch(
			/--create-prerelease|release-evidence\.ts\s+package/,
		);
		const upload = requiredStep(
			steps,
			(step) =>
				step.run ===
				'bun scripts/release-evidence.ts upload --fragment "$EVIDENCE_FRAGMENT" --assets-dir "$EVIDENCE_OUT" --tag "$RELEASE_TAG" --execute',
		);
		expect(upload).toBeGreaterThan(collect);
		const build = requiredStep(
			release,
			(step) => step.name === "Build and smoke the exact npm package tarball",
		);
		const lines = commands(release[build]?.run);
		const stamp = lines.indexOf(
			'bun scripts/stamp-version-from-tag.ts "$RELEASE_TAG"',
		);
		expect(stamp).toBeGreaterThanOrEqual(0);
		expect(
			lines.indexOf("bun scripts/test-package-artifact.ts build \\"),
		).toBeGreaterThan(stamp);
		const bind = requiredStep(
			release,
			(step) =>
				step.name === "Bind npm publish input to this immutable release run",
		);
		expect(bind).toBeGreaterThan(build);
		const checks = commands(release[bind]?.run);
		expect(checks[0]).toBe("set -euo pipefail");
		const predicate = checks.findIndex((line) =>
			line.includes('.packageVersion == ($tag | ltrimstr("v"))'),
		);
		expect(predicate).toBeGreaterThan(0);
		expect(checks[predicate - 8]).toBe("jq -e \\");
		expect(checks[predicate + 1]).toBe(
			'"$OUTPUT_DIR/candidate-identity.json" >/dev/null',
		);
		expect(
			checks.slice(predicate - 7, predicate),
			"immutable verification arguments",
		).toEqual([
			'--arg repository "$GITHUB_REPOSITORY" \\',
			'--argjson runId "$RELEASE_RUN_ID" \\',
			'--argjson attempt "$RELEASE_RUN_ATTEMPT" \\',
			'--arg commit "$CANDIDATE_COMMIT" \\',
			'--arg tag "$RELEASE_TAG" \\',
			'--arg tarball "$TARBALL_NAME" \\',
			'--arg digest "$TARBALL_SHA256" \\',
		]);
		// Run only the filter, with fixed test data and no shell evaluation.
		const filter = /^'([^']+)' \\$/.exec(checks[predicate] ?? "")?.[1];
		if (!filter)
			throw new Error("expected a single quoted jq identity predicate");
		const identity = {
			schemaVersion: 1,
			repository: "fixture/project",
			workflowPath: ".github/workflows/release.yml",
			releaseRunId: 99,
			releaseRunAttempt: 2,
			candidateCommit: "a".repeat(40),
			tag: "v1.0.0-rc.2",
			packageVersion: "1.0.0-rc.2",
			tarball: "candidate.tgz",
			tarballSha256: "b".repeat(64),
		};
		const check = (input: Record<string, unknown>) =>
			spawnSync(
				"jq",
				[
					"-e",
					"--arg",
					"repository",
					identity.repository,
					"--argjson",
					"runId",
					String(identity.releaseRunId),
					"--argjson",
					"attempt",
					String(identity.releaseRunAttempt),
					"--arg",
					"commit",
					identity.candidateCommit,
					"--arg",
					"tag",
					identity.tag,
					"--arg",
					"tarball",
					identity.tarball,
					"--arg",
					"digest",
					identity.tarballSha256,
					filter,
				],
				{ input: JSON.stringify(input), timeout: 5000, encoding: "utf8" },
			);
		const valid = check(identity);
		expect(valid.status, valid.error?.message ?? valid.stderr).toBe(0);
		expect(valid.stdout.trim()).toBe("true");
		for (const [field, wrong] of Object.entries({
			schemaVersion: 2,
			repository: "other/project",
			workflowPath: ".github/workflows/other.yml",
			releaseRunId: 98,
			releaseRunAttempt: 1,
			candidateCommit: "c".repeat(40),
			tag: "v1.0.0-rc.1",
			packageVersion: "1.0.0-rc.1",
			tarball: "replaced.tgz",
			tarballSha256: "d".repeat(64),
		})) {
			const denied = check({ ...identity, [field]: wrong });
			expect(denied.status, `refuse wrong ${field}`).toBe(1);
			expect(denied.stdout.trim(), `reject ${field} without crashing`).toBe(
				"false",
			);
		}
	});
});

it.skipIf(process.platform === "win32")(
	"R5E22 rollback verifies every byte before printing the appropriate dry-run tag",
	() => {
		const root = mkdtempSync(join(tmpdir(), "rollback-"));
		try {
			for (const name of [
				"mktemp",
				"rm",
				"awk",
				"shasum",
				"sed",
				"openssl",
				"grep",
				"cat",
			]) {
				const source = Bun.which(name);
				if (!source) throw new Error(`missing fixture utility ${name}`);
				symlinkSync(source, join(root, name));
			}
			const main = "webtransport-native.darwin-arm64.node";
			const platforms = ["darwin-x64", "linux-x64-gnu", "win32-x64-msvc"];
			const otherAssets = platforms.map((platform) => {
				const name = "webtransport-native." + platform + ".node";
				const hash = new Bun.CryptoHasher("sha256")
					.update(platform)
					.digest("hex");
				return { name, platform, hash };
			});
			const digest = new Bun.CryptoHasher("sha256")
				.update("valid")
				.digest("hex");
			const integrity =
				"sha512-" +
				new Bun.CryptoHasher("sha512").update("package").digest("base64");
			const fake = (name: string, body: string) =>
				writeFileSync(join(root, name), "#!/bin/sh\nset -eu\n" + body + "\n", {
					mode: 0o755,
				});
			fake(
				"npm",
				[
					'[ "$1" = view ] || exit 78',
					'case "$*" in',
					'*" version") echo 1.0.0-rc.1 ;;',
					`*" dist.integrity") echo "${integrity}"; if [ "$MODE" = registry ]; then exit 19; fi ;;`,
					'*" dist-tags --json") echo "{}"; if [ "$MODE" = tags ]; then exit 13; fi ;;',
					"*) exit 99 ;; esac",
				].join("\n"),
			);
			fake(
				"gh",
				[
					'[ "$1 $2" = "release download" ] || exit 78',
					`printf valid > ${main}`,
					`echo "${digest}  ${main}" > SHA256SUMS`,
					...otherAssets.map(
						({ name, platform, hash }) =>
							`printf %s ${platform} > ${name}; echo "${hash}  ${name}" >> SHA256SUMS`,
					),
					`if [ "$MODE" = binary ]; then printf invalid > ${main}; fi`,
					'if [ "$MODE" = duplicate ]; then sed -n 1p SHA256SUMS > copy; cat copy >> SHA256SUMS; echo unchecked > unlisted.node; fi',
					'if [ "$MODE" = foreign ]; then echo unexpected > alternate.tgz; exit 0; fi; if [ "$MODE" = legacy ]; then printf package > alternate.tgz; exit 0; fi; if [ "$MODE" = ambiguous ]; then printf package > alternate.tgz; fi',
					'if [ "$MODE" = extra ]; then echo unchecked > unlisted.node; fi',
					'if [ "$MODE" = damaged ]; then echo corrupt > webtransport-bun-webtransport-1.0.0-rc.1.tgz; else printf package > webtransport-bun-webtransport-1.0.0-rc.1.tgz; fi',
				].join("\n"),
			);
			const run = (mode: string, bad = "1.0.0-rc.2", target = "v1.0.0-rc.1") =>
				spawnSync(
					"/bin/sh",
					[join(PROJECT_ROOT, "scripts/rollback-drill.sh"), target, bad],
					{
						env: { PATH: root, TMPDIR: root, MODE: mode },
						encoding: "utf8",
						timeout: 3000,
					},
				);
			const commandsFor = (output: string) =>
				output
					.split("\n")
					.map((line) => line.trim())
					.filter((line) =>
						/\b(?:bun\s+add|npm\s+(?:dist-tag|deprecate))\b/.test(line),
					);
			const planFor = (bad: string, channel: string) => [
				"bun add @webtransport-bun/webtransport@1.0.0-rc.1",
				"npm dist-tag add @webtransport-bun/webtransport@1.0.0-rc.1 " + channel,
				'npm deprecate "@webtransport-bun/webtransport@' +
					bad +
					'" "<message: what is broken, upgrade or pin to 1.0.0-rc.1>"',
			];
			const control = run("valid");
			expect(control.status, control.stderr).toBe(0);

			expect(control.stdout, "bad release candidate moves next only").toContain(
				"@1.0.0-rc.1 next",
			);
			expect(control.stdout).not.toContain("@1.0.0-rc.1 latest");
			expect(commandsFor(control.stdout), "exact RC rollback commands").toEqual(
				planFor("1.0.0-rc.2", "next"),
			);
			const stable = run("valid", "1.0.0");
			expect(stable.status, stable.stderr).toBe(0);

			expect(stable.stdout).toContain("@1.0.0-rc.1 latest");
			expect(
				commandsFor(stable.stdout),
				"exact stable rollback commands",
			).toEqual(planFor("1.0.0", "latest"));
			expect(
				run("valid", "1.0.0", "v1.0.0-rc.1\ninvalid").stderr,
				"rollback rejects multiline tag",
			).toContain("release tag must look like");
			expect(
				run("valid", "1.0.0-rc.01").stderr,
				"invalid bad version cannot enter runbook",
			).toContain("distinct bad version");
			expect(run("valid", "1.0.0", "v1.0.0-rc.1\ninvalid").status).toBe(2);
			expect(run("valid", "1.0.0-rc.01").status).toBe(2);
			expect(run("valid", "1.0.0-rc.1").status).toBe(2);
			const tags = run("tags");
			expect(tags.stderr, "failed dist-tags lookup must be visible").toContain(
				"could not read current npm dist-tags",
			);
			expect(tags.status).toBe(1);
			const binary = run("binary");
			expect(binary.status, "modified listed binary must fail").toBe(1);
			expect(binary.stdout).not.toContain("Rollback runbook");
			const duplicate = run("duplicate");
			expect(
				duplicate.stderr,
				"duplicate checksum cannot replace missing member",
			).toContain("invalid prebuild checksum list");
			expect(duplicate.status).toBe(1);
			const ambiguous = run("ambiguous");
			expect(ambiguous.status).toBe(1);
			expect(ambiguous.stderr).toContain("ambiguous rollback tarball set");
			const damaged = run("damaged");
			expect(damaged.stderr, "mismatched release tarball must fail").toContain(
				"does not match the npm tarball",
			);
			expect(damaged.status).toBe(1);
			const foreign = run("foreign");
			expect(
				foreign.stderr,
				"foreign tarball cannot be treated as missing",
			).toContain("does not match the npm tarball");
			expect(foreign.status).toBe(1);
			const legacy = run("legacy");
			expect(legacy.status, legacy.stderr).toBe(0);
			expect(legacy.stdout).toContain("alternate.tgz matches npm");
			const extra = run("extra");
			expect(extra.stderr, "missing binary checksum must fail").toContain(
				"cover every downloaded prebuild",
			);
			expect(extra.status).toBe(1);
			const registry = run("registry");
			expect(
				registry.stderr,
				"registry command failure invalidates integrity",
			).toContain("no dist.integrity");
			expect(registry.status).toBe(1);
			rmSync(join(root, "gh"));
			fake(
				"curl",
				[
					'while [ "$1" != -o ]; do shift; done',
					'case "$2" in',
					`SHA256SUMS) echo "${digest}  ${main}" > "$2"; ${otherAssets.map(({ name, hash }) => `echo "${hash}  ${name}" >> "$2";`).join(" ")} printf 200 ;;`,
					...otherAssets.map(
						({ name, platform }) =>
							`${name}) printf %s ${platform} > "$2"; printf 200 ;;`,
					),
					`${main}) printf valid > "$2"; printf 200 ;;`,
					'*.tgz) printf "%s" "$MODE" ;;',
					"*) printf 404 ;; esac",
				].join("\n"),
			);
			const absent = run("404");
			expect(absent.status, absent.stderr).toBe(0);
			expect(absent.stdout).toContain("tarball integrity comparison skipped");
			const unavailable = run("503");
			expect(
				unavailable.stderr,
				"server failure is not an absent tarball",
			).toContain("HTTP 503");
			expect(unavailable.status).toBe(1);
			for (const [cause, failure] of Object.entries({
				tags,
				binary,
				duplicate,
				ambiguous,
				damaged,
				foreign,
				extra,
				registry,
				unavailable,
			})) {
				expect(
					commandsFor(failure.stdout + "\n" + failure.stderr),
					"no rollback commands after " + cause,
				).toEqual([]);
			}
		} finally {
			rmSync(root, { recursive: true, force: true });
		}
	},
	15000,
);
