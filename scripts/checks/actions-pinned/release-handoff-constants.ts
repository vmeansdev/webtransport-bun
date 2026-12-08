export const RELEASE_ATTEMPT_ARTIFACT =
	"npm-publish-input-$" + "{{ steps.release-run.outputs.run_attempt }}";
export const RELEASE_RUN_ID_EXPRESSION = "$" + "{{ env.RELEASE_RUN_ID }}";
export const GITHUB_TOKEN_EXPRESSION = "$" + "{{ github.token }}";
export const VERIFIED_TARBALL_EXPRESSION =
	"$" + "{{ steps.candidate.outputs.tarball }}";
export const VERIFIED_DIGEST_EXPRESSION =
	"$" + "{{ steps.candidate.outputs.digest }}";
export const RELEASE_RUN_ID_SOURCE =
	"$" + "{{ github.event.workflow_run.id || inputs.release_run_id }}";
export const EXPECTED_COMMIT_SOURCE =
	"$" + "{{ steps.release-run.outputs.candidate_commit }}";
export const EXPECTED_TAG_SOURCE =
	"$" + "{{ steps.release-run.outputs.release_tag }}";
export const EXPECTED_ATTEMPT_SOURCE =
	"$" + "{{ steps.release-run.outputs.run_attempt }}";
export const EXACT_RELEASE_RUN_JQ_COMMAND = [
	"jq -e",
	'--argjson runId "$RELEASE_RUN_ID"',
	'--arg repository "$EXPECTED_REPOSITORY"',
	'--arg workflow "$EXPECTED_RELEASE_WORKFLOW"',
	`'.id == $runId and .event == "push" and .status == "completed" and .conclusion == "success" and .head_repository.full_name == $repository and ((.path == $workflow) or (.path | startswith($workflow + "@"))) and (.head_branch | test("^v[0-9]+\\\\.[0-9]+\\\\.[0-9]+([-.][0-9A-Za-z.-]+)?$")) and (.head_sha | test("^[0-9a-f]{40}$")) and (.run_attempt >= 1)'`,
	'"$RUN_JSON" >/dev/null || exit 1',
].join(" ");
export const EXACT_CANDIDATE_JQ_COMMAND = [
	"jq -e",
	'--arg repository "$EXPECTED_REPOSITORY"',
	'--arg workflow "$EXPECTED_RELEASE_WORKFLOW"',
	'--argjson runId "$RELEASE_RUN_ID"',
	'--argjson attempt "$EXPECTED_ATTEMPT"',
	'--arg commit "$EXPECTED_COMMIT"',
	'--arg tag "$EXPECTED_TAG"',
	'--arg tarball "$TARBALL_NAME"',
	`'.schemaVersion == 1 and .repository == $repository and .workflowPath == $workflow and .releaseRunId == $runId and .releaseRunAttempt == $attempt and .candidateCommit == $commit and .tag == $tag and .tarball == $tarball and (.tarballSha256 | test("^[0-9a-f]{64}$"))'`,
	'"$IDENTITY" >/dev/null || exit 1',
].join(" ");
export const EXACT_RELEASE_RUN_COMMANDS = [
	"set -euo pipefail",
	'if [ "$GITHUB_REPOSITORY" != "$EXPECTED_REPOSITORY" ]; then',
	'echo "::error::Refusing to publish from unexpected repository $GITHUB_REPOSITORY"',
	"exit 1",
	"fi",
	'case "$GITHUB_WORKFLOW_REF" in',
	'"$EXPECTED_REPOSITORY/$EXPECTED_PUBLISH_WORKFLOW"@*) ;;',
	"*)",
	'echo "::error::Unexpected publish workflow identity $GITHUB_WORKFLOW_REF"',
	"exit 1",
	";;",
	"esac",
	'if [[ ! "$RELEASE_RUN_ID" =~ ^[0-9]+$ ]]; then',
	'echo "::error::release_run_id must be numeric"',
	"exit 1",
	"fi",
	'RUN_JSON="$RUNNER_TEMP/release-run.json"',
	'gh api "repos/$GITHUB_REPOSITORY/actions/runs/$RELEASE_RUN_ID" > "$RUN_JSON"',
	EXACT_RELEASE_RUN_JQ_COMMAND,
	'echo "candidate_commit=$(jq -er \'.head_sha\' "$RUN_JSON")" >> "$GITHUB_OUTPUT"',
	'echo "release_tag=$(jq -er \'.head_branch\' "$RUN_JSON")" >> "$GITHUB_OUTPUT"',
	'echo "run_attempt=$(jq -er \'.run_attempt\' "$RUN_JSON")" >> "$GITHUB_OUTPUT"',
];
export const EXACT_CANDIDATE_COMMANDS = [
	"set -euo pipefail",
	'INPUT_DIR="$RUNNER_TEMP/npm-publish-input"',
	'IDENTITY="$INPUT_DIR/candidate-identity.json"',
	'test -f "$IDENTITY"',
	"mapfile -t TARBALLS < <(find \"$INPUT_DIR\" -maxdepth 1 -name '*.tgz' -type f -print)",
	`if [ "\${#TARBALLS[@]}" -ne 1 ]; then`,
	`echo "::error::Expected exactly one downloaded tarball, found \${#TARBALLS[@]}"`,
	"exit 1",
	"fi",
	`TARBALL="\${TARBALLS[0]}"`,
	'TARBALL_NAME="$(basename "$TARBALL")"',
	'FILE_COUNT="$(find "$INPUT_DIR" -maxdepth 1 -type f | wc -l | tr -d \' \')"',
	'if [ "$FILE_COUNT" -ne 2 ]; then',
	'echo "::error::npm-publish-input must contain only candidate identity and one tarball"',
	"exit 1",
	"fi",
	EXACT_CANDIDATE_JQ_COMMAND,
	'EXPECTED_DIGEST="$(jq -er \'.tarballSha256\' "$IDENTITY")"',
	'ACTUAL_DIGEST="$(shasum -a 256 "$TARBALL" | cut -d\' \' -f1)"',
	'if [ "$ACTUAL_DIGEST" != "$EXPECTED_DIGEST" ]; then',
	'echo "::error::Downloaded tarball digest does not match candidate identity"',
	"exit 1",
	"fi",
	'echo "commit=$EXPECTED_COMMIT" >> "$GITHUB_OUTPUT"',
	'echo "tag=$EXPECTED_TAG" >> "$GITHUB_OUTPUT"',
	'echo "tarball=$TARBALL" >> "$GITHUB_OUTPUT"',
	'echo "digest=$EXPECTED_DIGEST" >> "$GITHUB_OUTPUT"',
];
export const EXACT_PUBLISH_JOB_ENV = [
	["RELEASE_RUN_ID", RELEASE_RUN_ID_SOURCE],
	["EXPECTED_REPOSITORY", "vmeansdev/webtransport-bun"],
	["EXPECTED_PUBLISH_WORKFLOW", ".github/workflows/publish.yml"],
	["EXPECTED_RELEASE_WORKFLOW", ".github/workflows/release.yml"],
] as const;
export const EXACT_RELEASE_RUN_ENV = [
	["GH_TOKEN", GITHUB_TOKEN_EXPRESSION],
] as const;
export const EXACT_CANDIDATE_ENV = [
	["EXPECTED_COMMIT", EXPECTED_COMMIT_SOURCE],
	["EXPECTED_TAG", EXPECTED_TAG_SOURCE],
	["EXPECTED_ATTEMPT", EXPECTED_ATTEMPT_SOURCE],
] as const;
