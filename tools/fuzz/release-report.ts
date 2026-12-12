import { scrubFile } from "../../scripts/release-evidence/lib/scrub.ts";

// libFuzzer's mutation log and recommended dictionary contain generated input.
// The final counters provide the measured work and duration for a passing run.
const FINAL_COUNT =
	/^stat::(?:number_of_executed_units|average_exec_per_sec|new_units_added|slowest_unit_time_sec|peak_rss_mb):[ \t]+\d+$/;
const COMPLETION = /^Done \d+ runs in \d+ second\(s\)$/;

export function fuzzCompletionOutput(output: string): string {
	return output
		.split(/\r?\n/)
		.filter((line) => COMPLETION.test(line) || FINAL_COUNT.test(line))
		.join("\n");
}

export function publicFuzzReport(report: unknown, root: string): Uint8Array {
	const result = scrubFile(
		"release-smoke.json",
		new TextEncoder().encode(JSON.stringify(report)),
		{ repoRoots: [root], redactHostPaths: true, forbiddenLiterals: [] },
	);
	if (!result.ok) throw new Error(result.problems.join("\n"));
	return result.data;
}
