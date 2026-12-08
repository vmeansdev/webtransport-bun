import { readdir } from "node:fs/promises";
import path from "node:path";

import { headCommit, outputRoot, root } from "./context.ts";
import {
	ensureOutputDirs,
	getCommandsDir,
	getSummaryPath,
	normalizeSlug,
	readJson,
	resolveInsideOutput,
	writeJsonNew,
	writeJsonReplacingRegularFile,
} from "./output-fs.ts";
import { validateCommandRecord, validateSummaryRecord } from "./validation.ts";

export async function writeRecordFromFile(
	slug: string,
	inputPath: string,
	baseOutputRoot = outputRoot,
): Promise<string> {
	await ensureOutputDirs(baseOutputRoot);
	const input = await readJson(path.resolve(root, inputPath));
	const record = validateCommandRecord(input);
	const outputPath = resolveInsideOutput(
		path.join("commands", `${normalizeSlug(slug)}.json`),
		baseOutputRoot,
	);
	await writeJsonNew(outputPath, record);
	return outputPath;
}

export async function writeSummary(
	baseOutputRoot = outputRoot,
): Promise<string> {
	await ensureOutputDirs(baseOutputRoot);
	const commandsDir = getCommandsDir(baseOutputRoot);
	const entries = (await readdir(commandsDir, { withFileTypes: true }))
		.filter((entry) => entry.isFile() && entry.name.endsWith(".json"))
		.map((entry) => entry.name)
		.sort();
	const records = [];
	for (const entry of entries) {
		const record = validateCommandRecord(
			await readJson(path.join(commandsDir, entry)),
		);
		records.push({
			name: record.name,
			path: `commands/${entry}`,
			artifactSha256: record.artifactSha256,
		});
	}
	const summary = validateSummaryRecord({
		schemaVersion: 1,
		kind: "summary",
		commit: headCommit,
		generatedAt: new Date().toISOString(),
		recordCount: records.length,
		records,
	});
	const summaryPath = getSummaryPath(baseOutputRoot);
	await writeJsonReplacingRegularFile(summaryPath, summary);
	return summaryPath;
}
