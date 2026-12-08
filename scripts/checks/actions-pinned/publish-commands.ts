import { commandLines, type StepBlock } from "./workflow-blocks.ts";

/** An `echo` of prose: nothing chained after it (outside its quoted text)
 * and no command substitution inside it. A trailing redirect into the job
 * summary or output file is allowed. */
export function isPlainEcho(command: string): boolean {
	if (!/^echo\s/.test(command)) return false;
	if (/\$\(/.test(command) || /(?<!\\)`/.test(command)) return false;
	const unquoted = command
		.replace(/"(?:[^"\\]|\\.)*"/g, '""')
		.replace(/'[^']*'/g, "''")
		.replace(/\s*>>?\s*""\s*$/, "");
	return !/[;&|<>]/.test(unquoted);
}
/** `publish` as a shell word (not part of a name like npm-publish-input). */
export const PUBLISH_WORD = /(?:^|[^\w-])publish(?![\w.-])/;
/** Shell constructs that could assemble a publish command at run time. */
export const SHELL_INDIRECTION =
	/(?:^|[\s;&|(`])(?:eval|exec|source|xargs|npx|pnpm|yarn|env)\s|\b(?:ba|z|da|k)?sh\s+-c\b|\bnode\s+(?:-e|--eval|-p|--print)\b|\bnpm\s+(?:exec|x|run-script|run)\b|\bbun\s+(?:-e|--eval|x)\b|\bbunx\b/;
/** The only two publish commands publish.yml may run, byte for byte. */
export const EXACT_STAGE_COMMANDS = [
	'npm stage publish "$TARBALL" --dry-run --ignore-scripts --access public --tag "$DIST_TAG" --registry=https://registry.npmjs.org/',
	'npm stage publish "$TARBALL" --ignore-scripts --access public --provenance --tag "$DIST_TAG" --registry=https://registry.npmjs.org/ --json > "$RUNNER_TEMP/npm-stage-publish.json"',
];
/** A command as the shell would spell its words: quotes and backslashes
 * removed, so `p""ublish`, `pub'l'ish` and `n\pm` read as `publish`/`npm`. */
export function shellWords(command: string): string {
	return command.replace(/["'\\]/g, "");
}
/** Any npm/bun invocation with a `publish` argument anywhere in the same
 * command, whatever options precede it (`npm --silent publish`,
 * `npm --loglevel warn publish`, `npm stage publish`). */
export const ANY_PUBLISH = /\b(?:npm|bun|npx)\b[^\n;&|]*\spublish(?=\s|$)/;

export function immediatelyRechecksDigest(
	step: StepBlock,
	publishCommand: string,
): boolean {
	const commands = commandLines(step);
	const publishIndex = commands.indexOf(publishCommand);
	if (publishIndex < 7) return false;
	const fiIndex = publishIndex - 1;
	const ifIndex = commands.findLastIndex(
		(command, index) =>
			index < fiIndex &&
			/^if\s+\[\s*"\$EXPECTED_DIGEST"\s*!=\s*"\$BOUND_DIGEST"\s*\]\s*\|\|\s*\[\s*"\$ACTUAL_DIGEST"\s*!=\s*"\$BOUND_DIGEST"\s*\]\s*;\s*then$/.test(
				command,
			),
	);
	if (ifIndex < 3 || commands[fiIndex] !== "fi") return false;
	const identityIndex = ifIndex - 3;
	const expectedIndex = ifIndex - 2;
	const actualIndex = ifIndex - 1;
	if (
		!/^IDENTITY=["']\$RUNNER_TEMP\/npm-publish-input\/candidate-identity\.json["']$/.test(
			commands[identityIndex] ?? "",
		) ||
		!/^EXPECTED_DIGEST=.*\bjq\s+-er\b.*\.tarballSha256.*["']\$IDENTITY["'].*$/.test(
			commands[expectedIndex] ?? "",
		) ||
		!/^ACTUAL_DIGEST=.*\b(?:shasum\s+-a\s+256|sha256sum)\b.*["']\$TARBALL["'].*$/.test(
			commands[actualIndex] ?? "",
		)
	) {
		return false;
	}
	const guarded = commands.slice(ifIndex + 1, fiIndex);
	return (
		guarded.length >= 1 &&
		guarded.at(-1) === "exit 1" &&
		guarded.slice(0, -1).every((command) => /^echo\s+/.test(command))
	);
}
