import { usesAlternateAcquisition } from "./alternate-acquisition.ts";
import {
	ANY_PUBLISH,
	EXACT_STAGE_COMMANDS,
	immediatelyRechecksDigest,
	isPlainEcho,
	PUBLISH_WORD,
	SHELL_INDIRECTION,
	shellWords,
} from "./publish-commands.ts";
import {
	EXACT_CANDIDATE_COMMANDS,
	EXACT_CANDIDATE_ENV,
	EXACT_PUBLISH_JOB_ENV,
	EXACT_RELEASE_RUN_COMMANDS,
	EXACT_RELEASE_RUN_ENV,
	GITHUB_TOKEN_EXPRESSION,
	RELEASE_ATTEMPT_ARTIFACT,
	RELEASE_RUN_ID_EXPRESSION,
	VERIFIED_DIGEST_EXPRESSION,
	VERIFIED_TARBALL_EXPRESSION,
} from "./release-handoff-constants.ts";
import { rejectStrayPublishCommands } from "./stray-publish.ts";
import {
	commandLines,
	hasExactCommands,
	hasExactEntries,
	hasPermission,
	type JobBlock,
	jobScalar,
	jobSection,
	logicalCommands,
	type StepBlock,
	stepBlocks,
	stepScalar,
	stepSection,
	usesCanonicalMappingKeys,
	workflowTriggerBlock,
} from "./workflow-blocks.ts";

export function validatePublishHandoff(
	lines: string[],
	jobs: JobBlock[],
	add: (line: number, message: string) => void,
): void {
	const workflowRunBlock = workflowTriggerBlock(lines, "workflow_run");
	const workflowDispatchBlock = workflowTriggerBlock(
		lines,
		"workflow_dispatch",
	);
	const workflowRun =
		workflowRunBlock.some((line) =>
			/^ {4}workflows:\s*\[release\]\s*$/.test(line),
		) &&
		workflowRunBlock.some((line) =>
			/^ {4}types:\s*\[completed\]\s*$/.test(line),
		);
	const workflowDispatch = workflowDispatchBlock.length > 0;
	const releaseRunInput = workflowDispatchBlock.some((line) =>
		/^ {6}release_run_id:\s*$/.test(line),
	);
	const publishJobs = jobs.filter((job) =>
		stepBlocks(lines, job).some((step) =>
			logicalCommands(step).some(
				(command) =>
					!isPlainEcho(command) && ANY_PUBLISH.test(shellWords(command)),
			),
		),
	);
	rejectStrayPublishCommands(lines, jobs, add);
	const job = publishJobs.length === 1 ? publishJobs[0] : undefined;
	const block = job ? lines.slice(job.start, job.end + 1) : [];
	const jobCondition = job ? jobScalar(lines, job, "if") : "";
	const manualMainOnly =
		/github\.event_name\s*==\s*['"]workflow_dispatch['"]/.test(jobCondition) &&
		/github\.ref\s*==\s*['"]refs\/heads\/main['"]/.test(jobCondition);
	let structured =
		workflowRun &&
		workflowDispatch &&
		releaseRunInput &&
		publishJobs.length === 1 &&
		Boolean(job) &&
		manualMainOnly &&
		hasPermission(block, "actions", "read");

	if (!job) {
		add(0, "publish must consume an exact release workflow-run artifact");
		add(0, "publish must use a structured immutable publish handoff");
		return;
	}

	const steps = stepBlocks(lines, job);
	const downloads = steps.filter((step) =>
		/^actions\/download-artifact@[0-9a-f]{40}$/i.test(
			stepScalar(step, "uses") ?? "",
		),
	);
	const download = downloads.length === 1 ? downloads[0] : undefined;
	const downloadInputs = download ? stepSection(download, "with") : new Map();
	const exactDownload =
		Boolean(download) &&
		stepScalar(download as StepBlock, "if") === undefined &&
		downloadInputs.get("name") === RELEASE_ATTEMPT_ARTIFACT &&
		downloadInputs.get("run-id") === RELEASE_RUN_ID_EXPRESSION &&
		downloadInputs.get("github-token") === GITHUB_TOKEN_EXPRESSION;
	structured &&= exactDownload;

	if (!structured) {
		add(
			job.start,
			"publish must consume an exact release workflow-run artifact",
		);
		add(job.start, "publish must use a structured immutable publish handoff");
	}

	const candidateSteps = steps.filter(
		(step) => stepScalar(step, "id") === "candidate",
	);
	const candidate = candidateSteps.length === 1 ? candidateSteps[0] : undefined;
	const releaseRunSteps = steps.filter(
		(step) => stepScalar(step, "id") === "release-run",
	);
	const releaseRun =
		releaseRunSteps.length === 1 ? releaseRunSteps[0] : undefined;
	const releaseRunCommands = releaseRun ? logicalCommands(releaseRun) : [];
	const candidateCommands = candidate ? logicalCommands(candidate) : [];
	const publishJobEnvironment = jobSection(lines, job, "env");
	const releaseRunEnvironment = releaseRun
		? stepSection(releaseRun, "env")
		: new Map<string, string>();
	const candidateEnvironment = candidate
		? stepSection(candidate, "env")
		: new Map<string, string>();
	const canonicalMappingKeys = usesCanonicalMappingKeys(lines);
	const noWorkflowEnvironment = !lines.some((line) => /^env:\s*/.test(line));
	const noRunDefaults =
		!lines.some((line) => /^defaults:\s*/.test(line)) &&
		!block.some((line) => /^ {4}defaults:\s*/.test(line));
	const liveReleaseRunDataflow =
		canonicalMappingKeys &&
		noWorkflowEnvironment &&
		noRunDefaults &&
		hasExactEntries(publishJobEnvironment, EXACT_PUBLISH_JOB_ENV) &&
		Boolean(releaseRun) &&
		stepScalar(releaseRun as StepBlock, "if") === undefined &&
		stepScalar(releaseRun as StepBlock, "shell") === undefined &&
		stepScalar(releaseRun as StepBlock, "continue-on-error") === undefined &&
		stepScalar(releaseRun as StepBlock, "working-directory") === undefined &&
		Boolean(download) &&
		(releaseRun as StepBlock).start < (download as StepBlock).start &&
		Boolean(candidate) &&
		(releaseRun as StepBlock).start < (candidate as StepBlock).start &&
		hasExactEntries(releaseRunEnvironment, EXACT_RELEASE_RUN_ENV) &&
		hasExactCommands(releaseRunCommands, EXACT_RELEASE_RUN_COMMANDS) &&
		hasExactEntries(candidateEnvironment, EXACT_CANDIDATE_ENV);
	if (!liveReleaseRunDataflow) {
		add(job.start, "publish must use live release-run metadata dataflow");
	}
	const candidateVerified =
		Boolean(candidate) &&
		stepScalar(candidate as StepBlock, "if") === undefined &&
		stepScalar(candidate as StepBlock, "shell") === undefined &&
		stepScalar(candidate as StepBlock, "continue-on-error") === undefined &&
		stepScalar(candidate as StepBlock, "working-directory") === undefined &&
		Boolean(download) &&
		(candidate as StepBlock).start > (download as StepBlock).start &&
		hasExactEntries(candidateEnvironment, EXACT_CANDIDATE_ENV) &&
		hasExactCommands(candidateCommands, EXACT_CANDIDATE_COMMANDS);
	if (!candidateVerified) {
		add(
			job.start,
			"publish must perform candidate identity and digest verification",
		);
	}

	const allCommands = steps.flatMap((step) =>
		commandLines(step).map((command) => ({ command, step })),
	);
	// Exact allowlist, on shell-continuation-joined commands: any command in
	// this job that mentions `publish` as a word (outside echo prose) must be
	// byte-identical to one of the two reviewed staging commands, so no flag
	// order, repeated --tag, `--provenance false`, preceding option or line
	// continuation can turn it into something else. Shell indirection that
	// could hide a publish is refused outright.
	const logical = steps.flatMap((step) =>
		logicalCommands(step).map((command) => ({ command, step })),
	);
	const strayPublish = logical.filter(
		({ command }) =>
			PUBLISH_WORD.test(shellWords(command)) &&
			!isPlainEcho(command) &&
			!EXACT_STAGE_COMMANDS.includes(command),
	);
	const indirection = logical.filter(({ command }) =>
		SHELL_INDIRECTION.test(shellWords(command)),
	);
	if (strayPublish.length > 0 || indirection.length > 0) {
		add(
			job.start,
			"npm publishing must stage the version (npm stage publish); a maintainer approves it with 2FA",
		);
	}
	if (usesAlternateAcquisition(steps, allCommands)) {
		add(job.start, "publish job uses forbidden alternate package acquisition");
	}

	const rebuilds = allCommands.some(({ command }) =>
		/(?:test-package-artifact\.ts\s+build\b|\bartifact:build\b|\b(?:npm|bun)\s+(?:run\s+)?build\b|\bnpm\s+pack\b)/.test(
			command,
		),
	);
	const publishCommands = allCommands.filter(({ command }) =>
		ANY_PUBLISH.test(command),
	);
	const canonicalPublishes = publishCommands.filter(({ command }) =>
		/^(?:npm\s+stage|npm|bun)\s+publish\b/.test(command),
	);
	// Every publish -- the dry run included -- is `npm stage publish` with no
	// way to flip the dry run back off: whatever npm makes of the flags, the
	// most any command in this job can do is stage a version.
	const unstaged = publishCommands.filter(
		({ command }) =>
			!/^npm\s+stage\s+publish\s/.test(command) ||
			/--no-dry-run\b|--dry-run=|--no-provenance\b|--provenance=/.test(command),
	);
	if (unstaged.length > 0)
		add(
			job.start,
			"npm publishing must stage the version (npm stage publish); a maintainer approves it with 2FA",
		);
	const finalPublishes = canonicalPublishes.filter(
		({ command }) => !/\s--dry-run(?:\s|$)/.test(command),
	);
	const publishUsesVerifiedTarball = canonicalPublishes.every(
		({ command, step }) =>
			stepScalar(step, "if") === undefined &&
			stepSection(step, "env").get("TARBALL") === VERIFIED_TARBALL_EXPRESSION &&
			stepSection(step, "env").get("BOUND_DIGEST") ===
				VERIFIED_DIGEST_EXPRESSION &&
			/^(?:npm\s+stage|npm|bun)\s+publish\s+(?:"\$TARBALL"|'\$TARBALL'|\$TARBALL|"\$\{TARBALL\}"|'\$\{TARBALL\}'|\$\{TARBALL\})(?:\s|$)/.test(
				command,
			),
	);
	const publishImmediatelyRechecksDigest = canonicalPublishes.every(
		({ command, step }) => immediatelyRechecksDigest(step, command),
	);
	if (!publishImmediatelyRechecksDigest) {
		add(
			job.start,
			"publish steps must immediately re-verify candidate digest before npm publish",
		);
	}
	const finalPublish = finalPublishes[0];
	const finalPublishValid =
		publishCommands.length === canonicalPublishes.length &&
		finalPublishes.length === 1 &&
		publishUsesVerifiedTarball &&
		publishImmediatelyRechecksDigest &&
		canonicalPublishes.every(
			({ step }) => step.start > (candidate?.start ?? Number.MAX_SAFE_INTEGER),
		) &&
		Boolean(candidate) &&
		(finalPublish?.step.start ?? -1) >
			(candidate?.start ?? Number.MAX_SAFE_INTEGER) &&
		/\s--provenance(?:\s|$)/.test(finalPublish?.command ?? "");
	// Pre-release versions must go to `next` and never move `latest`: every
	// publish passes --tag "$DIST_TAG", computed in the same step from the
	// verified package version.
	const distTagged =
		canonicalPublishes.length > 0 &&
		canonicalPublishes.every(
			({ command, step }) =>
				/\s--tag\s+"\$DIST_TAG"(?:\s|$)/.test(command) &&
				commandLines(step).some((line) =>
					/^DIST_TAG="\$\(jq -er 'if \(\.packageVersion \| contains\("-"\)\) then "next" else "latest" end' "\$RUNNER_TEMP\/npm-publish-input\/candidate-identity\.json"\)"$/.test(
						line,
					),
				),
		);
	if (!distTagged) {
		add(
			job.start,
			'publish must pass --tag "$DIST_TAG" (next for pre-release versions, latest otherwise)',
		);
	}
	if (rebuilds || !finalPublishValid) {
		add(
			job.start,
			"publish job must not rebuild or replace the verified tarball",
		);
	}
}
