import {
	EXACT_STAGE_COMMANDS,
	isPlainEcho,
	PUBLISH_WORD,
	SHELL_INDIRECTION,
	shellWords,
} from "./publish-commands.ts";
import {
	type JobBlock,
	logicalCommands,
	stepBlocks,
} from "./workflow-blocks.ts";

export function rejectStrayPublishCommands(
	lines: string[],
	jobs: JobBlock[],
	add: (line: number, message: string) => void,
): void {
	// Every job in this workflow, not just the one found above: a command
	// that mentions publish must be one of the two reviewed staging commands,
	// and shell indirection is refused anywhere in the file.
	for (const otherJob of jobs) {
		const stray = stepBlocks(lines, otherJob).flatMap((step) =>
			logicalCommands(step).filter(
				(command) =>
					!isPlainEcho(command) &&
					PUBLISH_WORD.test(shellWords(command)) &&
					!EXACT_STAGE_COMMANDS.includes(command),
			),
		);
		const indirect = stepBlocks(lines, otherJob).flatMap((step) =>
			logicalCommands(step).filter((command) =>
				SHELL_INDIRECTION.test(shellWords(command)),
			),
		);
		if (stray.length > 0 || indirect.length > 0) {
			add(
				otherJob.start,
				"npm publishing must stage the version (npm stage publish); a maintainer approves it with 2FA",
			);
		}
	}
}
