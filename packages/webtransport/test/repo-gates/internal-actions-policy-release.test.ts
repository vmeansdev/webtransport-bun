import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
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

describe("GitHub Actions release policy", () => {
	it("requires coverage and both advisory measurement reports before release", () => {
		const workflow = parseWorkflow(RELEASE_WORKFLOW);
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
			"sudo apt-get install -y clang lld llvm",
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
		expect(LOCAL_CI_SCRIPT).toContain(".github/release-toolchain.json");
		expect(LOCAL_CI_SCRIPT).toContain("RUST_TOOLCHAIN");
		expect(LOCAL_CI_SCRIPT).toContain('cargo +"$RUST_TOOLCHAIN" fmt --check');
		expect(LOCAL_CI_SCRIPT).toContain(
			'rustup run "$RUST_TOOLCHAIN" bun run build:native',
		);
		expect(LOCAL_CI_SCRIPT).toContain(
			"cargo install cargo-audit --locked --version",
		);
		expect(LOCAL_CI_SCRIPT).toContain('cargo +"$RUST_TOOLCHAIN" audit');
		expect(LOCAL_CI_SCRIPT).toContain(
			'cargo +"$RUST_TOOLCHAIN" audit --file crates/wasm/Cargo.lock',
		);
	});

	it("runs the WASM interop checks in the installed Safari, Firefox and Chrome on macOS", () => {
		const job = TEST_WORKFLOW.slice(
			TEST_WORKFLOW.indexOf("\n  wasm-installed-browsers:"),
			TEST_WORKFLOW.indexOf("\n  wasm-i686:"),
		);
		expect(job).toContain("needs: [wasm]");
		expect(job).toContain("runs-on: macos-latest");
		expect(job).toContain("browser: [safari, firefox, chrome]");
		expect(job).toContain("fail-fast: false");
		expect(job).toContain("name: wasm-pkg");
		expect(job).toContain('bun run "test:wasm-server:$BROWSER"');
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
		expect(runner).toContain('["open", "-a", "Safari", url]');
		expect(runner).toContain('"-profile"');
		expect(runner).toContain("--user-data-dir=");
		expect(runner).not.toContain("ignore-certificate-errors");
		expect(runner).toContain("Bun.sleep(RESULT_MS)");
	});

	it("runs the WASM interop specs in WebKit on macOS against the wasm job's package", () => {
		const job = TEST_WORKFLOW.slice(
			TEST_WORKFLOW.indexOf("\n  wasm-webkit:"),
			TEST_WORKFLOW.indexOf("\n  wasm-i686:"),
		);
		expect(job).toContain("needs: [wasm]");
		expect(job).toContain("runs-on: macos-latest");
		expect(job).toContain("name: wasm-pkg");
		expect(job).toContain("bun run playwright install webkit");
		expect(job).toContain(
			"WASM_INTEROP_BROWSER=webkit bun run playwright test -c playwright.wasm.config.ts",
		);
		expect(TEST_WORKFLOW).toContain("path: crates/wasm/pkg/");
	});

	it("runs the WASM interop specs in Firefox as well as Chromium", () => {
		expect(TEST_WORKFLOW).toContain(
			"bun run playwright install --with-deps firefox",
		);
		expect(TEST_WORKFLOW).toContain(
			"WASM_INTEROP_BROWSER=firefox bun run playwright test -c playwright.wasm.config.ts",
		);
		// The evidence run names no browser, so it stays on the Chromium default.
		expect(TEST_WORKFLOW).toContain(
			"INTEROP_EVIDENCE=1 bun run playwright test -c playwright.wasm.config.ts",
		);
		const config = readFileSync(
			join(PROJECT_ROOT, "tools", "interop", "playwright.wasm.config.ts"),
			"utf8",
		);
		expect(config).toContain('process.env.WASM_INTEROP_BROWSER ?? "chromium"');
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
		for (const command of [
			"test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport --features dangerous-configuration,self-signed,quinn",
			"test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml",
		]) {
			const step = job?.steps?.find((step) => step.run === `cargo ${command}`);
			expect(step).toBeDefined();
			expect(step).not.toHaveProperty("if");
			expect(LOCAL_CI_SCRIPT).toContain(`cargo +"$RUST_TOOLCHAIN" ${command}`);
		}
	});

	it("runs the WASM engine and its Chromium interop in local CI", () => {
		for (const step of [
			'cargo +"$RUST_TOOLCHAIN" test --manifest-path crates/wasm/Cargo.toml',
			"WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm",
			"WEBTRANSPORT_REQUIRE_WASM=1 bun run test:wasm:interop",
			"bun run test:interop:wasm-server",
		]) {
			expect(LOCAL_CI_SCRIPT).toContain(step);
		}
		expect(ROOT_PACKAGE_JSON.scripts?.["test:interop:wasm-server"]).toContain(
			"playwright test -c playwright.wasm.config.ts",
		);
	});

	it("makes the documented native build resolve the exact release Rust toolchain", () => {
		expect(ROOT_PACKAGE_JSON.scripts?.["build:native"]).toBe(
			"bun scripts/build-native.ts",
		);
		expect(ROOT_PACKAGE_JSON.devDependencies?.["@napi-rs/cli"]).toBe(
			RELEASE_TOOLCHAIN.napiRsCli[0],
		);
		expect(NATIVE_BUILD_SCRIPT).toContain(".github");
		expect(NATIVE_BUILD_SCRIPT).toContain("release-toolchain.json");
		expect(NATIVE_BUILD_SCRIPT).toContain(
			'"rustup",\n\t\t"run",\n\t\trustToolchain',
		);
		expect(NATIVE_BUILD_SCRIPT).toContain('"node_modules", "@napi-rs", "cli"');
		expect(NATIVE_BUILD_SCRIPT).not.toContain(
			'bun",\n\t\t"x",\n\t\t"@napi-rs/cli"',
		);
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
		expect(releaseNpm).toBeDefined();
		expect(releaseNpm).toContain("Direct npm publishing is disabled");
		expect(releaseNpm).not.toContain("npm publish -w");
	});

	it("produces CI evidence artifacts for the command-record claims", () => {
		const workflow = parseWorkflow(TEST_WORKFLOW);
		const collector = workflow.jobs?.["release-evidence"];
		const expr = (inner: string) => `$${"{{"} ${inner} }}`;
		expect(collector?.needs).toEqual([
			"test",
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
		expect(collector?.steps?.[0]?.run).toContain('all(.[]; . == "success")');
		for (const artifact of [
			`release-evidence-native-gates-${expr("matrix.os")}`,
			`release-evidence-runtime-consumers-${expr("matrix.os")}-node${expr("matrix.node-version")}`,
			"release-evidence-wasm-gates",
			"release-evidence-wasm-interop",
			"release-evidence-cross-platform",
			"release-evidence-runtime-consumers",
		])
			expect(TEST_WORKFLOW).toContain(`name: ${artifact}`);
		for (const recorded of [
			`--name "cargo-test-${expr("runner.os")}" -- cargo test --workspace`,
			"--name test-wasm -- bun run test:wasm",
			"--name wasm-qpack --",
			"--name wasm-multi-session --",
			"--name wasm-0rtt --",
			"--name wasm-facade --",
		])
			expect(TEST_WORKFLOW).toContain(recorded);
	});

	it("publishes pre-release versions to the next dist-tag only", () => {
		expect(PUBLISH_WORKFLOW).toContain(
			'if (.packageVersion | contains("-")) then "next" else "latest" end',
		);
		expect(PUBLISH_WORKFLOW).toContain(
			'bun scripts/stamp-version-from-tag.ts "$RELEASE_TAG" --check',
		);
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
		expect(PUBLISH_WORKFLOW).toContain(
			'npm stage publish "$TARBALL" --ignore-scripts --access public --provenance --tag "$DIST_TAG"',
		);
		expect(PUBLISH_WORKFLOW).toContain(
			'echo "stage_id=$STAGE_ID" >> "$GITHUB_OUTPUT"',
		);
		expect(PUBLISH_WORKFLOW).toContain('>> "$GITHUB_STEP_SUMMARY"');
		expect(PUBLISH_WORKFLOW).toContain(
			"stage_id: ${{ steps.stage.outputs.stage_id }}",
		);
		expect(PUBLISH_WORKFLOW).toContain('node-version: "22.23.1"');
		expect(PUBLISH_WORKFLOW).toContain("npm install --global npm@11.18.0");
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
		expect(gate.if).toContain("!contains(github.ref_name, '-')");
		expect(gate.run).toContain("--ga-tag");
		expect(gate.run).toContain("--require-ready");
		const verifyWorkflow = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "release-evidence-verify.yml"),
			"utf8",
		);
		expect(verifyWorkflow).toContain("schedule:");
		expect(verifyWorkflow).toContain("verify --require-ready");
		expect(verifyWorkflow).toContain("verify --integrity-only");
	});

	it("has CI producers for the fault-matrix and supply-chain claims", () => {
		const test = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "test.yml"),
			"utf8",
		);
		const faultJob = test.slice(
			test.indexOf("\n  fault-matrix:"),
			test.indexOf("\n  test:"),
		);
		expect(faultJob).toContain("playwright.fault.config.ts");
		expect(faultJob).toContain('INTEROP_EVIDENCE: "1"');
		expect(faultJob).toContain(
			"verify-evidence.ts --interop fault-matrix-report.json",
		);
		expect(faultJob).toContain("name: release-evidence-fault-matrix");
		const faultSteps = parseWorkflow(test).jobs?.["fault-matrix"]?.steps ?? [];
		const validation = faultSteps.findIndex(
			(step) => step.id === "validate_fault",
		);
		const upload = faultSteps.findIndex(
			(step) => step.name === "Upload fault-matrix evidence",
		);
		expect(validation).toBeGreaterThanOrEqual(0);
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
		expect(faultConfig).toContain("./evidence-sanitizer.ts");
		expect(faultConfig).toContain('"fault-matrix-report.json"');
		const supply = readFileSync(
			join(PROJECT_ROOT, ".github", "workflows", "supply-chain.yml"),
			"utf8",
		);
		expect(supply).toContain("workflow_dispatch:");
		expect(supply).toContain("if: startsWith(github.ref, 'refs/tags/v')");
		expect(supply).toContain(
			'stamp-version-from-tag.ts "$GITHUB_REF_NAME" --check',
		);
		expect(supply).toContain('"@webtransport-bun/webtransport@$VERSION"');
		expect(supply).toContain("--name npm-audit-signatures");
		expect(supply).toContain("npm audit signatures");
		expect(supply).toContain("name: release-evidence-supply-chain");
		// publish.yml only stages: the audit refuses until the version is live.
		const refuse = supply.indexOf("Refuse until the version is live on npm");
		expect(refuse).toBeGreaterThan(-1);
		expect(refuse).toBeLessThan(supply.indexOf("--name npm-install-published"));
		expect(supply).toContain('if [ "$LIVE" != "$VERSION" ]; then');
		expect(supply).toContain("is not live on npm yet");
		expect(supply).not.toMatch(/contents:\s*write|id-token|secrets\./);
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
		// distributed-scale only supplies the advisory campaign outcome.
		expect(evidence?.needs).toEqual(["release", "distributed-scale"]);
		expect(evidence?.if).toContain("contains(github.ref_name, '-')");
		expect(evidence?.permissions).toEqual({
			actions: "read",
			contents: "write",
		});
		expect(RELEASE_WORKFLOW).toContain(
			"prerelease: $" + "{{ contains(github.ref_name, '-') }}",
		);
		expect(RELEASE_WORKFLOW).toContain(
			"bun scripts/release-evidence.ts upload",
		);
		expect(RELEASE_WORKFLOW).toContain("--redact-host-paths");
		expect(RELEASE_WORKFLOW).not.toContain("--create-prerelease");
		// CI evidence is the run's own artifacts, fetched by name.
		expect(RELEASE_WORKFLOW).toContain("bun scripts/release-evidence.ts fetch");
		expect(RELEASE_WORKFLOW).not.toContain("release-evidence.ts package");
		// The published version is stamped from the tag before the tarball is
		// built, and the candidate identity records it.
		expect(RELEASE_WORKFLOW).toContain(
			'bun scripts/stamp-version-from-tag.ts "$RELEASE_TAG"',
		);
		expect(RELEASE_WORKFLOW).toContain(
			'.packageVersion == ($tag | ltrimstr("v"))',
		);
	});
});
