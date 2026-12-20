import { read, report } from "./context.ts";

const WORKFLOW = ".github/workflows/test.yml";
const JOB = "test";

// The lint steps of the cross-OS test job and the condition each runs under.
// Without them CI never runs this gate or clippy on the workspace; the wasm
// and fuzz clippy steps are pinned with the rest of linux-rust-checks in
// internal-actions-policy-release.test.ts.
const LINT_STEPS: { run: string; if?: string }[] = [
	{ run: "bun scripts/check-rust-lints.ts" },
	{
		run: "cargo clippy --locked --workspace --all-targets -- -D warnings",
		if: "runner.os == 'Linux'",
	},
	{
		run: "cargo clippy --workspace --locked --all-targets -- -D clippy::all -D warnings",
		if: "runner.os == 'Windows'",
	},
];

type Step = Record<string, unknown>;

export function checkCiSteps(): void {
	const doc = Bun.YAML.parse(read(WORKFLOW)) as {
		jobs?: Record<string, Step>;
	};
	const job = doc?.jobs?.[JOB];
	const where = `${WORKFLOW} jobs.${JOB}`;
	if (!job || "if" in job || "continue-on-error" in job)
		report(
			where,
			"must exist and run unconditionally; it runs the Rust lint gate and clippy",
		);
	const steps = (Array.isArray(job?.steps) ? job.steps : []) as Step[];
	for (const want of LINT_STEPS) {
		const matches = steps.filter((s) => s.run === want.run);
		const step = matches[0];
		if (matches.length !== 1 || !step) {
			report(
				where,
				`must run \`${want.run}\` in exactly one step; it is a CI lint gate`,
			);
			continue;
		}
		if (step.if !== want.if || "continue-on-error" in step || "shell" in step)
			report(
				where,
				`the \`${want.run}\` step must run ${want.if ? `only if ${want.if}` : "unconditionally"} and fail the job, with no continue-on-error or shell override`,
			);
	}
}
