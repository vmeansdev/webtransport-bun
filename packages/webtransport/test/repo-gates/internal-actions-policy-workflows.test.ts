import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	createPolicyRunner,
	gh,
	mutatePublishWorkflow,
	mutatePublishWorkflowOccurrence,
	PIN,
	parseWorkflow,
	runH7SoakInputValidation,
	runSoakInputValidation,
	SOAK_WORKFLOW,
} from "../helpers/actions-policy-setup";

setDefaultTimeout(30_000);

const { runPolicy, cleanup } = createPolicyRunner();
afterEach(cleanup);

describe("GitHub Actions release policy", () => {
	it("rejects npm publishing without OIDC and provenance", () => {
		const result = runPolicy(`
jobs:
  publish:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - run: npm publish
        env:
          NODE_AUTH_TOKEN: \${{ secrets.NPM_TOKEN }}
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("id-token: write");
		expect(result.stderr).toContain("--provenance");
		expect(result.stderr).toContain("long-lived token");
		expect(result.stderr).toContain("exact npm CLI version");
	});

	it("rejects publishing from mutable GitHub release assets", () => {
		const result = runPolicy(
			`
on:
  release:
    types: [published]
jobs:
  publish:
    permissions:
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - run: npm install --global npm@11.18.0
      - run: gh release download v1.0.0
      - run: npm publish package.tgz --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"publish must consume an exact release workflow-run artifact",
		);
	});

	it("rejects comments and no-op strings posing as an immutable handoff", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      # name: npm-publish-input
      # run-id: \${{ env.RELEASE_RUN_ID }}
      # github-token: \${{ github.token }}
      - run: echo "candidate-identity.json .repository .workflowPath .releaseRunId .releaseRunAttempt .candidateCommit .tag .tarball .tarballSha256"
      - run: npm install --global npm@11.18.0
      - run: npm publish package.tgz --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("structured immutable publish handoff");
	});

	it("rejects an artifact download that skips identity and digest verification", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@${PIN}
        with:
          name: npm-publish-input-\${{ steps.release-run.outputs.run_attempt }}
          run-id: \${{ env.RELEASE_RUN_ID }}
          github-token: \${{ github.token }}
      - run: npm install --global npm@11.18.0
      - run: npm publish package.tgz --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"candidate identity and digest verification",
		);
	});

	it("rejects rebuilding or publishing a tarball other than the verified output", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@${PIN}
        with:
          name: npm-publish-input-\${{ steps.release-run.outputs.run_attempt }}
          run-id: \${{ env.RELEASE_RUN_ID }}
          github-token: \${{ github.token }}
      - id: candidate
        run: |
          jq -e '.repository and .workflowPath and .releaseRunId and .releaseRunAttempt and .candidateCommit and .tag and .tarball and .tarballSha256' candidate-identity.json
          EXPECTED_DIGEST="$(jq -r .tarballSha256 candidate-identity.json)"
          ACTUAL_DIGEST="$(shasum -a 256 downloaded.tgz | cut -d' ' -f1)"
          if [ "$ACTUAL_DIGEST" != "$EXPECTED_DIGEST" ]; then exit 1; fi
          echo "tarball=downloaded.tgz" >> "$GITHUB_OUTPUT"
      - run: bun scripts/test-package-artifact.ts build
      - run: npm install --global npm@11.18.0
      - run: npm publish rebuilt.tgz --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("must not rebuild or replace");
	});

	it("rejects alternate network acquisition in the publishing job", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@${PIN}
        with:
          name: npm-publish-input-\${{ steps.release-run.outputs.run_attempt }}
          run-id: \${{ env.RELEASE_RUN_ID }}
          github-token: \${{ github.token }}
      - run: curl -fsSLo alternate.tgz https://example.invalid/package.tgz
      - run: npm install --global npm@11.18.0
      - run: npm publish alternate.tgz --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("alternate package acquisition");
	});

	it("rejects an earlier-only digest check followed by tarball replacement", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    if: >-
      (github.event_name == 'workflow_dispatch' &&
       github.ref == 'refs/heads/main') ||
      github.event.workflow_run.conclusion == 'success'
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@${PIN}
        with:
          name: npm-publish-input-\${{ steps.release-run.outputs.run_attempt }}
          run-id: \${{ env.RELEASE_RUN_ID }}
          github-token: \${{ github.token }}
      - id: candidate
        run: |
          INPUT_DIR="$RUNNER_TEMP/npm-publish-input"
          IDENTITY="$INPUT_DIR/candidate-identity.json"
          jq -e '.schemaVersion and .repository and .workflowPath and .releaseRunId and .releaseRunAttempt and .candidateCommit and .tag and .tarball and .tarballSha256' "$IDENTITY"
          EXPECTED_DIGEST="$(jq -er '.tarballSha256' "$IDENTITY")"
          ACTUAL_DIGEST="$(shasum -a 256 "$INPUT_DIR/downloaded.tgz" | cut -d' ' -f1)"
          if [ "$ACTUAL_DIGEST" != "$EXPECTED_DIGEST" ]; then
            exit 1
          fi
          TARBALL="$INPUT_DIR/downloaded.tgz"
          echo "tarball=$TARBALL" >> "$GITHUB_OUTPUT"
      - run: npm install --global npm@11.18.0
      - name: Publish replaced input
        env:
          TARBALL: \${{ steps.candidate.outputs.tarball }}
        run: |
          cp replacement.tgz "$TARBALL"
          npm publish "$TARBALL" --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("immediately re-verify candidate digest");
	});

	it("rejects hardcoded candidate metadata posing as release-run dataflow", () => {
		const result = runPolicy(
			`
on:
  workflow_run:
    workflows: [release]
    types: [completed]
  workflow_dispatch:
    inputs:
      release_run_id:
        required: true
jobs:
  publish:
    if: >-
      (github.event_name == 'workflow_dispatch' &&
       github.ref == 'refs/heads/main') ||
      github.event.workflow_run.conclusion == 'success'
    permissions:
      actions: read
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    env:
      RELEASE_RUN_ID: "123456"
    steps:
      - id: release-run
        run: |
          echo "candidate_commit=0123456789abcdef0123456789abcdef01234567" >> "$GITHUB_OUTPUT"
          echo "release_tag=v1.0.0" >> "$GITHUB_OUTPUT"
          echo "run_attempt=1" >> "$GITHUB_OUTPUT"
      - uses: actions/download-artifact@${PIN}
        with:
          name: npm-publish-input-\${{ steps.release-run.outputs.run_attempt }}
          run-id: \${{ env.RELEASE_RUN_ID }}
          github-token: \${{ github.token }}
      - id: candidate
        env:
          EXPECTED_COMMIT: 0123456789abcdef0123456789abcdef01234567
          EXPECTED_TAG: v1.0.0
          EXPECTED_ATTEMPT: "1"
        run: |
          INPUT_DIR="$RUNNER_TEMP/npm-publish-input"
          IDENTITY="$INPUT_DIR/candidate-identity.json"
          TARBALL="$INPUT_DIR/candidate.tgz"
          jq -e --arg repository "vmeansdev/webtransport-bun" --arg workflow ".github/workflows/release.yml" --argjson runId "123456" --argjson attempt "$EXPECTED_ATTEMPT" --arg commit "$EXPECTED_COMMIT" --arg tag "$EXPECTED_TAG" --arg tarball "candidate.tgz" '.schemaVersion == 1 and .repository == $repository and .workflowPath == $workflow and .releaseRunId == $runId and .releaseRunAttempt == $attempt and .candidateCommit == $commit and .tag == $tag and .tarball == $tarball and (.tarballSha256 | test("^[0-9a-f]{64}$"))' "$IDENTITY"
          EXPECTED_DIGEST="$(jq -er '.tarballSha256' "$IDENTITY")"
          ACTUAL_DIGEST="$(shasum -a 256 "$TARBALL" | cut -d' ' -f1)"
          if [ "$ACTUAL_DIGEST" != "$EXPECTED_DIGEST" ]; then
            exit 1
          fi
          echo "tarball=$TARBALL" >> "$GITHUB_OUTPUT"
          echo "digest=$EXPECTED_DIGEST" >> "$GITHUB_OUTPUT"
      - run: npm install --global npm@11.18.0
      - name: Publish hardcoded candidate
        env:
          TARBALL: \${{ steps.candidate.outputs.tarball }}
          BOUND_DIGEST: \${{ steps.candidate.outputs.digest }}
        run: |
          IDENTITY="$RUNNER_TEMP/npm-publish-input/candidate-identity.json"
          EXPECTED_DIGEST="$(jq -er '.tarballSha256' "$IDENTITY")"
          ACTUAL_DIGEST="$(shasum -a 256 "$TARBALL" | cut -d' ' -f1)"
          if [ "$EXPECTED_DIGEST" != "$BOUND_DIGEST" ] || [ "$ACTUAL_DIGEST" != "$BOUND_DIGEST" ]; then
            echo "digest mismatch"
            exit 1
          fi
          npm publish "$TARBALL" --provenance
`,
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("live release-run metadata dataflow");
	});

	it("rejects release-run jq identity validation with a swallowed failure branch", () => {
		const result = runPolicy(
			mutatePublishWorkflow(
				'"$RUN_JSON" >/dev/null',
				'"$RUN_JSON" >/dev/null || :',
			),
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("live release-run metadata dataflow");
	});

	it("rejects candidate jq identity validation with a swallowed failure branch", () => {
		const result = runPolicy(
			mutatePublishWorkflow(
				'"$IDENTITY" >/dev/null',
				'"$IDENTITY" >/dev/null || :',
			),
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"candidate identity and digest verification",
		);
	});

	it("rejects disabled errexit in release-run identity validation", () => {
		const result = runPolicy(
			mutatePublishWorkflowOccurrence("set -euo pipefail", "set +e", 1),
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("live release-run metadata dataflow");
	});

	it("rejects disabled errexit in candidate identity validation", () => {
		const result = runPolicy(
			mutatePublishWorkflowOccurrence("set -euo pipefail", "set +e", 2),
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"candidate identity and digest verification",
		);
	});

	it("rejects release-run shell state and executable shadowing", () => {
		const preambleMutations = [
			"jq() { return 0; }",
			"function exit() { return 0; }",
			"trap 'exit 0' EXIT",
			'PATH="$RUNNER_TEMP/bin:$PATH"',
			"shopt -s expand_aliases\n          alias jq=true",
		];
		for (const preamble of preambleMutations) {
			const result = runPolicy(
				mutatePublishWorkflow(
					'          set -euo pipefail\n          if [ "$GITHUB_REPOSITORY" != "$EXPECTED_REPOSITORY" ]; then',
					`          set -euo pipefail\n          ${preamble}\n          if [ "$GITHUB_REPOSITORY" != "$EXPECTED_REPOSITORY" ]; then`,
				),
				"publish.yml",
			);
			expect(result.status, preamble).toBe(1);
			expect(result.stderr, preamble).toContain(
				"live release-run metadata dataflow",
			);
		}
	});

	it("rejects a command prefix on release-run identity validation", () => {
		const result = runPolicy(
			mutatePublishWorkflow("          jq -e \\", "          command jq -e \\"),
			"publish.yml",
		);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("live release-run metadata dataflow");
	});

	it("rejects injected publish environment used for shell shadowing", () => {
		const mutations = [
			[
				"permissions: {}\n\nconcurrency:",
				"permissions: {}\n\nenv:\n  BASH_ENV: /tmp/shadow-jq\n\nconcurrency:",
			],
			[
				"      EXPECTED_RELEASE_WORKFLOW: .github/workflows/release.yml",
				"      EXPECTED_RELEASE_WORKFLOW: .github/workflows/release.yml\n      PATH: /tmp/shadow-bin",
			],
			[
				"          GH_TOKEN: $" + "{{ github.token }}",
				"          GH_TOKEN: $" +
					"{{ github.token }}\n          BASH_ENV: /tmp/shadow-jq",
			],
			[
				"          GH_TOKEN: $" + "{{ github.token }}",
				"          GH_TOKEN: $" +
					'{{ github.token }}\n          "BASH_FUNC_jq%%": "() { return 0; }"',
			],
		];
		for (const [search, replacement] of mutations) {
			const result = runPolicy(
				mutatePublishWorkflow(search ?? "", replacement ?? ""),
				"publish.yml",
			);
			expect(result.status, replacement).toBe(1);
			expect(result.stderr, replacement).toContain(
				"live release-run metadata dataflow",
			);
		}
	});

	it("rejects candidate preamble and environment shadowing", () => {
		const mutations = [
			[
				'          set -euo pipefail\n          INPUT_DIR="$RUNNER_TEMP/npm-publish-input"',
				'          set -euo pipefail\n          jq() { return 0; }\n          INPUT_DIR="$RUNNER_TEMP/npm-publish-input"',
			],
			[
				"          EXPECTED_ATTEMPT: $" +
					"{{ steps.release-run.outputs.run_attempt }}",
				"          EXPECTED_ATTEMPT: $" +
					"{{ steps.release-run.outputs.run_attempt }}\n          BASH_ENV: /tmp/shadow-jq",
			],
		];
		for (const [search, replacement] of mutations) {
			const result = runPolicy(
				mutatePublishWorkflow(search ?? "", replacement ?? ""),
				"publish.yml",
			);
			expect(result.status, replacement).toBe(1);
			expect(result.stderr, replacement).toContain(
				"candidate identity and digest verification",
			);
		}
	});

	it("rejects noncanonical workflow environment keys", () => {
		const environmentKeys = ['"env"', '!!str "env"', "&environment env"];

		for (const environmentKey of environmentKeys) {
			const result = runPolicy(
				mutatePublishWorkflow(
					"permissions: {}\n\nconcurrency:",
					`permissions: {}\n\n${environmentKey}:\n  BASH_ENV: /tmp/shadow-jq\n\nconcurrency:`,
				),
				"publish.yml",
			);
			expect(result.status, environmentKey).toBe(1);
		}
	});

	it("rejects workflow and publish-job run defaults", () => {
		const mutations = [
			[
				"workflow shell",
				"permissions: {}\n\nconcurrency:",
				"permissions: {}\n\ndefaults:\n  run:\n    shell: bash --noprofile --norc --init-file /tmp/attacker {0}\n\nconcurrency:",
			],
			[
				"quoted workflow shell",
				"permissions: {}\n\nconcurrency:",
				'permissions: {}\n\n"defaults":\n  "run":\n    "shell": bash --noprofile --norc --init-file /tmp/attacker {0}\n\nconcurrency:',
			],
			[
				"job working directory",
				"    runs-on: ubuntu-24.04\n    timeout-minutes: 25",
				"    runs-on: ubuntu-24.04\n    defaults:\n      run:\n        working-directory: /tmp\n    timeout-minutes: 25",
			],
			[
				"quoted job shell",
				"    runs-on: ubuntu-24.04\n    timeout-minutes: 25",
				'    runs-on: ubuntu-24.04\n    "defaults":\n      "run":\n        "shell": bash --noprofile --norc --init-file /tmp/attacker {0}\n    timeout-minutes: 25',
			],
		] as const;

		for (const [name, search, replacement] of mutations) {
			const result = runPolicy(
				mutatePublishWorkflow(search, replacement),
				"publish.yml",
			);
			expect(result.status, name).toBe(1);
		}
	});

	it("fails closed for quoted publish workflow structural keys", () => {
		const mutations = [
			["jobs", "jobs:", '"jobs":'],
			["publish", "  publish:", '  "publish":'],
			["steps", "    steps:", '    "steps":'],
			["run", "        run: |", '        "run": |'],
			[
				"shell",
				"        run: |\n          set -euo pipefail",
				'        "shell": bash --noprofile --norc --init-file /tmp/attacker {0}\n        run: |\n          set -euo pipefail',
			],
		] as const;

		for (const [name, search, replacement] of mutations) {
			const result = runPolicy(
				mutatePublishWorkflow(search, replacement),
				"publish.yml",
			);
			expect(result.status, name).toBe(1);
		}
	});

	it("requires an environment variable for dispatch input in shell source", () => {
		for (const body of [
			"github.event.inputs.campaign_seed",
			"inputs.campaign_seed",
			"inputs['campaign_seed']",
			"format('}} {0}', github.event.inputs.campaign_seed)",
			"format('it''s }} {0}', github [ 'event' ] . inputs.campaign_seed)",
			"github.ref_name || inputs.campaign_seed",
			"toJSON(github['event']['inputs'])",
		]) {
			const expression = gh(body);
			const result = runPolicy(`
jobs:
  soak:
    steps:
      - run: |
          echo "${expression}"
`);
			expect(result.status, body).toBe(1);
			expect(result.stderr).toContain("must pass through step env");

			const accepted = runPolicy(`
jobs:
  soak:
    steps:
      - env:
          CAMPAIGN_SEED: ${expression}
        run: |
          echo "$CAMPAIGN_SEED"
`);
			expect(accepted.status, accepted.stderr).toBe(0);
		}
		const folded = runPolicy(`
jobs:
  soak:
    steps:
      - "run": >+
          echo "${gh("inputs.campaign_seed")}"
`);
		expect(folded.status).toBe(1);
		expect(folded.stderr).toContain("must pass through step env");
		const literal = runPolicy(`
jobs:
  soak:
    steps:
      - run: echo "${gh("format('it''s }} inputs.example {0}', steps.inputs.outputs.result)")}"
`);
		expect(literal.status, literal.stderr).toBe(0);
		const second = runPolicy(`
jobs:
  soak:
    steps:
      - run: echo "${gh("github.ref_name")} ${gh("inputs.campaign_seed")}"
`);
		expect(second.status).toBe(1);
		expect(second.stderr).toContain("must pass through step env");
	});

	it("validates soak inputs against shell metacharacters and bounded lengths", () => {
		expect(runSoakInputValidation().status).toBe(0);
		for (const [key, value] of [
			["CANDIDATE_REF", "refs/tags/v1;touch /tmp/pwned"],
			["CAMPAIGN_SEED", "seed$(id)"],
			["CONTINUITY_TOKEN", "token && echo pwned"],
		] as const) {
			const result = runSoakInputValidation({ [key]: value });
			expect(result.status, key).toBe(1);
		}
		for (const [key, maximum] of [
			["CANDIDATE_REF", 200],
			["CAMPAIGN_SEED", 128],
			["CONTINUITY_TOKEN", 256],
		] as const) {
			expect(
				runSoakInputValidation({ [key]: "x".repeat(maximum) }).status,
				key,
			).toBe(0);
			expect(
				runSoakInputValidation({ [key]: "x".repeat(maximum + 1) }).status,
				key,
			).toBe(1);
		}
	});

	for (const key of ["DATAGRAM_BATCH", "SEGMENT_INDEX"] as const) {
		it(`rejects ${key} outside shell integer range`, () => {
			expect(runSoakInputValidation({ [key]: "9".repeat(32) }).status).toBe(1);
		});
	}
	it("refuses heap debugging in a fixed H7 run", () => {
		expect(runH7SoakInputValidation({ HEAP_DEBUG: "1" }).status).toBe(1);
	});
	it("refuses H7 workflow tags without a matching candidate ref", () => {
		expect(runH7SoakInputValidation({ CANDIDATE_REF: "" }).status).toBe(1);
	});
	it("bounds the datagram batch and RSS ceiling soak inputs", () => {
		for (const [key, value] of [
			["DATAGRAM_BATCH", ""],
			["DATAGRAM_BATCH", "-1"],
			["DATAGRAM_BATCH", "257"],
			["DATAGRAM_BATCH", "1.5"],
			["DATAGRAM_BATCH", undefined],
			["RSS_CEILING_MB", ""],
			["RSS_CEILING_MB", "0"],
			["RSS_CEILING_MB", "-1"],
			["RSS_CEILING_MB", "1.5"],
			["RSS_CEILING_MB", undefined],
		] as const) {
			const result = runSoakInputValidation({ [key]: value });
			expect(result.status, `${key}=${String(value)}`).toBe(1);
		}
		expect(runSoakInputValidation({ DATAGRAM_BATCH: "0" }).status).toBe(0);
		expect(runSoakInputValidation({ DATAGRAM_BATCH: "256" }).status).toBe(0);
		expect(runSoakInputValidation({ RSS_CEILING_MB: "1" }).status).toBe(0);
	});

	it("declares the new soak inputs and threads them into the validator and run", () => {
		const workflow = parseWorkflow(SOAK_WORKFLOW);
		const inputs = (
			Bun.YAML.parse(SOAK_WORKFLOW) as {
				on?: {
					workflow_dispatch?: {
						inputs?: Record<string, { default?: unknown; required?: boolean }>;
					};
				};
			}
		).on?.workflow_dispatch?.inputs;
		expect(inputs?.datagram_batch?.default).toBe("64");
		expect(inputs?.datagram_batch?.required).toBe(true);
		expect(inputs?.rss_ceiling_mb?.default).toBe("1750");
		expect(inputs?.rss_ceiling_mb?.required).toBe(true);
		// Existing lanes keep their current defaults, so a routine 1h/24h/72h
		// dispatch behaves exactly as before.
		expect(inputs?.committed_abort_mb?.default).toBe("1500");
		expect(inputs?.duration_hours?.default).toBe("1");
		expect(inputs?.runner_mode?.default).toBe("shared");

		const steps = workflow.jobs?.soak?.steps ?? [];
		const validateIndex = steps.findIndex(
			(step) => step.name === "Validate campaign inputs",
		);
		const checkoutIndex = steps.findIndex((step) =>
			String(step.uses ?? "").startsWith("actions/checkout@"),
		);
		expect(checkoutIndex).toBe(0);
		expect(validateIndex).toBe(1);
		const validateEnv = (steps[validateIndex]?.env ?? {}) as Record<
			string,
			string
		>;
		expect(validateEnv.DATAGRAM_BATCH).toBe(
			gh("github.event.inputs.datagram_batch"),
		);
		expect(validateEnv.RSS_CEILING_MB).toBe(
			gh("github.event.inputs.rss_ceiling_mb"),
		);
		expect(validateEnv.COMMITTED_ABORT_MB).toBe(
			gh("github.event.inputs.committed_abort_mb"),
		);
		expect(validateEnv.CANDIDATE_COMMIT).toBe(
			gh("github.event.inputs.candidate_commit"),
		);
		expect(validateEnv.HEAP_DEBUG).toBe(gh("github.event.inputs.heap_debug"));
		expect(String(steps[validateIndex]?.run)).toMatch(
			/^\s*env -u ACTUAL_HEAD bash scripts\/validate-soak-inputs\.sh\s*$/m,
		);
		expect(validateEnv.WORKFLOW_REF).toBe(gh("github.ref"));
		expect(validateEnv.WORKFLOW_SHA).toBe(gh("github.sha"));
		expect(validateEnv).not.toHaveProperty("ACTUAL_HEAD");

		const capacityEnv = (steps.find(
			(step) => step.name === "Profile runner capacity",
		)?.env ?? {}) as Record<string, string>;
		expect(capacityEnv.WORKFLOW_REF).toBe(gh("github.ref"));
		expect(capacityEnv.CANDIDATE_REF).toBe(
			gh("github.event.inputs.candidate_ref"),
		);

		expect((workflow as Record<string, unknown>)["run-name"]).toBe(
			`soak-long-${gh("inputs.campaign_seed")}`,
		);
		const segment = steps.find((step) => step.id === "soak");
		const segmentEnv = segment?.env as Record<string, string>;
		expect(segmentEnv.INPUT_CANDIDATE_COMMIT).toBe(
			gh("github.event.inputs.candidate_commit"),
		);
		expect(segmentEnv.INPUT_DATAGRAM_BATCH).toBe(
			gh("github.event.inputs.datagram_batch"),
		);
		expect(segmentEnv.INPUT_RSS_CEILING_MB).toBe(
			gh("github.event.inputs.rss_ceiling_mb"),
		);
		expect(segmentEnv.INPUT_HEAP_DEBUG).toBe(
			gh("github.event.inputs.heap_debug"),
		);
		const command = String(segment?.run)
			.replace(/\\\r?\n\s*/g, " ")
			.split("\n")
			.find((line) => line.includes("bun tools/load/soak-addon.ts"))
			?.replace(/[ \t]+/g, " ");
		expect(command).toContain(
			"WEBTRANSPORT_DATAGRAM_BATCH=$INPUT_DATAGRAM_BATCH ",
		);
		expect(command).toContain("SOAK_RSS_CEIL_MB=$INPUT_RSS_CEILING_MB ");
		expect(command).toContain(
			"env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS bun tools/load/soak-addon.ts",
		);
		const aggregateEnv = steps.find(
			(step) => step.name === "Aggregate the complete campaign",
		)?.env as Record<string, string>;
		expect(aggregateEnv.WEBTRANSPORT_DATAGRAM_BATCH).toBe(
			gh("github.event.inputs.datagram_batch"),
		);
		expect(aggregateEnv.SOAK_RSS_CEIL_MB).toBe(
			gh("github.event.inputs.rss_ceiling_mb"),
		);
	});

	it("pins the hosted H7 tag identity and its fixed capacity profile", () => {
		expect(runH7SoakInputValidation().status).toBe(0);
		for (const [key, value] of [
			["WORKFLOW_REF", "refs/heads/main"],
			["WORKFLOW_SHA", "89abcdef0123456789abcdef0123456789abcdef"],
			["ACTUAL_HEAD", "fedcba9876543210fedcba9876543210fedcba98"],
			[
				"CANDIDATE_REF",
				"refs/tags/h7-batch-delivery-fedcba9876543210fedcba9876543210fedcba98",
			],
			["DURATION_HOURS", "1"],
			["RUNNER_TYPE", "github-hosted"],
			["RUNNER_MODE", "shared"],
			["SEGMENT_COUNT", "5"],
			["DATAGRAM_BATCH", "32"],
			["RSS_CEILING_MB", "1024"],
			["COMMITTED_ABORT_MB", "1500"],
			// Rejected by the earlier index-within-count rule rather than by the
			// H7 tuple itself; the tuple arm is defense in depth.
			["SEGMENT_INDEX", "2"],
		] as const) {
			expect(runH7SoakInputValidation({ [key]: value }).status, key).toBe(1);
		}
		// Non-H7 lanes keep the previous candidate-ref policy.
		expect(
			runSoakInputValidation({ CANDIDATE_REF: "refs/tags/v1.0.0" }).status,
		).toBe(0);
		expect(runSoakInputValidation({ CANDIDATE_REF: "" }).status).toBe(0);

		// A qualifying H7 runner must never take the shared halving or the
		// small-profile downscale branches.
		const capacityRun = String(
			(parseWorkflow(SOAK_WORKFLOW).jobs?.soak?.steps ?? []).find(
				(step) => step.name === "Profile runner capacity",
			)?.run ?? "",
		);
		const fixed =
			capacityRun
				.split('if [ "$H7_FIXED" = "1" ]; then')[1]
				?.split("elif")[0] ?? "";
		expect(fixed).toMatch(/^\s*PROFILE="h7-fixed-large"$/m);
		expect(fixed).toMatch(/^\s*SOAK_SESSIONS=500$/m);
		expect(fixed).toMatch(/^\s*SOAK_DATAGRAMS_PER_SEC=500$/m);
		expect(fixed).toMatch(/^\s*SOAK_STREAMS_PER_SEC=5$/m);
		expect(fixed).toContain('[ "$CPUS" -lt 5 ]');
		expect(fixed).toContain('[ "$MEM_KB" -lt 8388608 ]');
		expect(fixed).toMatch(/^\s*exit 1$/m);
		expect(capacityRun).toContain("H7 hosted lane requires >= 5 CPUs");
		expect(capacityRun).toContain("H7_FIXED=1");
		expect(capacityRun).toMatch(/if \[ "\$H7_FIXED" != "1" \]/);
	});
	it("checks canonical campaign numbers before starting work", () => {
		for (const [key, value] of [
			["SEGMENT_INDEX", "01"],
			["SEGMENT_COUNT", "01"],
			["DATAGRAM_BATCH", "064"],
			["RSS_CEILING_MB", "01"],
			["COMMITTED_ABORT_MB", "00"],
			["RSS_CEILING_MB", "9007199254740992"],
			["COMMITTED_ABORT_MB", "9007199254740992"],
			["HEAP_DEBUG", "2"],
			["HEAP_DEBUG", "01"],
		] as const)
			expect(
				runSoakInputValidation({ [key]: value }).status,
				`${key}=${value}`,
			).toBe(1);
		for (const key of ["RSS_CEILING_MB", "COMMITTED_ABORT_MB"]) {
			expect(
				runSoakInputValidation({ [key]: "9007199254740991" }).status,
				key,
			).toBe(0);
		}
		expect(runSoakInputValidation({ COMMITTED_ABORT_MB: "0" }).status).toBe(0);
		expect(runSoakInputValidation({ HEAP_DEBUG: "1" }).status).toBe(0);
		expect(runSoakInputValidation({ HEAP_DEBUG: "0" }).status).toBe(0);
		expect(runH7SoakInputValidation({ HEAP_DEBUG: "0" }).status).toBe(0);
	});

	// Eight Windows bash startups can exceed one test timeout.
	describe("executes the H7 capacity decision at the physical runner boundaries", () => {
		const script = parseWorkflow(SOAK_WORKFLOW).jobs?.soak?.steps?.find(
			(step) => step.name === "Profile runner capacity",
		)?.run;
		if (typeof script !== "string") throw new Error("Missing capacity script");
		const run = (cpu: string, mem: string, h7 = true) => {
			const dir = mkdtempSync(join(tmpdir(), "wt-capacity-"));
			const output = join(dir, "github-env");
			const ref = h7
				? `refs/tags/h7-batch-delivery-${"a".repeat(40)}`
				: "refs/heads/main";
			try {
				writeFileSync(output, "");
				const result = spawnSync(
					"bash",
					[
						"-ec",
						`
            nproc() { printf '%s\\n' "$CPU_FIXTURE"; }
            df() { printf 'header\\nroot 64G 32G 32G 50%% /\\n'; }
            awk() {
                if [[ "$*" == *"/proc/meminfo"* ]]; then printf '%s\\n' "$MEM_FIXTURE"; else command awk "$@"; fi
            }
            ${script}
        `,
					],
					{
						env: {
							PATH: process.env.PATH,
							GITHUB_ENV: output,
							GITHUB_WORKSPACE: dir,
							WORKFLOW_REF: ref,
							CANDIDATE_REF: ref,
							RUNNER_MODE_INPUT: h7 ? "dedicated" : "shared",
							CPU_FIXTURE: cpu,
							MEM_FIXTURE: mem,
						},

						encoding: "utf8",
						timeout: 5000,
					},
				);
				if (result.error) throw result.error;
				expect(result.signal).toBeNull();
				return {
					status: result.status,
					stderr: result.stderr,
					values: Object.fromEntries(
						readFileSync(output, "utf8")
							.trim()
							.split(/\r?\n/)
							.filter(Boolean)
							.map((line) => line.split("=")),
					),
				};
			} finally {
				rmSync(dir, {
					recursive: true,
					force: true,
					maxRetries: 4,
					retryDelay: 50,
				});
			}
		};
		it("accepts the exact minimum", () => {
			const ok = run("5", "8388608");
			expect(ok.status, ok.stderr).toBe(0);
			expect(ok.values).toMatchObject({
				SOAK_PROFILE: "h7-fixed-large",
				SOAK_SESSIONS: "500",
				SOAK_DATAGRAMS_PER_SEC: "500",
				SOAK_STREAMS_PER_SEC: "5",
				RUNNER_CPUS: "5",
				RUNNER_MEM_MB: "8192",
			});
		}, 7000);
		for (const [cpu, mem] of [
			["4", "8388608"],
			["5", "8388607"],
			["", "8388608"],
			["5", ""],
			["bogus", "8388608"],
			["5", "malformed"],
		] as const) {
			it(`rejects cpu=${cpu}, mem=${mem}`, () => {
				const denied = run(cpu, mem);
				expect(denied.status, `cpu=${cpu},mem=${mem}`).toBe(1);
				expect(denied.values).toEqual({});
			}, 7000);
		}
		it("retains the shared profile", () => {
			const shared = run("4", "8388608", false);
			expect(shared.status, shared.stderr).toBe(0);
			expect(shared.values).toMatchObject({
				SOAK_PROFILE: "medium",
				SOAK_SESSIONS: "150",
				SOAK_DATAGRAMS_PER_SEC: "150",
				SOAK_STREAMS_PER_SEC: "2",
			});
		}, 7000);
	});
});
