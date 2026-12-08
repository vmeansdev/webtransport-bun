import { runSelfTest } from "./release-evidence/generate/self-test.ts";
import { fail } from "./release-evidence/generate/validation.ts";
import {
	writeRecordFromFile,
	writeSummary,
} from "./release-evidence/generate/writers.ts";

function readFlag(flag: string): string | undefined {
	const index = process.argv.indexOf(flag);
	if (index === -1) {
		return undefined;
	}
	return process.argv[index + 1];
}

async function main(): Promise<void> {
	if (process.argv.includes("--self-test")) {
		await runSelfTest();
		return;
	}

	const command = process.argv[2];
	if (command === "record") {
		const slug = readFlag("--slug");
		const input = readFlag("--input");
		if (!slug || !input) {
			fail(
				"Usage: bun scripts/generate-release-evidence.ts record --slug <slug> --input <json>",
			);
		}
		const outputPath = await writeRecordFromFile(slug, input);
		console.log(outputPath);
		return;
	}

	if (command === "summary") {
		const outputPath = await writeSummary();
		console.log(outputPath);
		return;
	}

	fail(
		[
			"Usage:",
			"  bun scripts/generate-release-evidence.ts --self-test",
			"  bun scripts/generate-release-evidence.ts record --slug <slug> --input <json>",
			"  bun scripts/generate-release-evidence.ts summary",
		].join("\n"),
	);
}

await main();
