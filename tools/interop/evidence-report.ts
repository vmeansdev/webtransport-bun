import { fileURLToPath } from "node:url";
import { sanitizeEvidenceDocument } from "./evidence-privacy.ts";

// The public Playwright configuration in the release content schema. In
// particular, argv and filteredProjects carry raw CLI options, project use
// settings and another copy of CI and git author metadata in Playwright 1.65.
const configFields = [
	"configFile",
	"rootDir",
	"forbidOnly",
	"fullyParallel",
	"globalSetup",
	"globalTeardown",
	"globalTimeout",
	"grep",
	"grepInvert",
	"maxFailures",
	"metadata",
	"preserveOutput",
	"projects",
	"quiet",
	"reporter",
	"reportSlowTests",
	"runAgents",
	"shard",
	"tags",
	"updateSnapshots",
	"updateSourceMethod",
	"version",
	"workers",
	"webServer",
];
const projectFields = [
	"outputDir",
	"repeatEach",
	"retries",
	"metadata",
	"id",
	"name",
	"testDir",
	"testIgnore",
	"testMatch",
	"timeout",
];

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

function selectFields(record: Record<string, unknown>, fields: string[]) {
	const selected = Object.fromEntries(
		Object.entries(record).filter(([key]) => fields.includes(key)),
	);
	if (Object.hasOwn(selected, "metadata")) {
		const workers = isRecord(selected.metadata)
			? selected.metadata.actualWorkers
			: undefined;
		selected.metadata =
			typeof workers === "number" ? { actualWorkers: workers } : {};
	}
	return selected;
}

/** Project the reporter configuration before redacting all retained values.
 * Results, errors and stats are checked unchanged by the release schema. */
export function sanitizeReport(
	document: unknown,
	root = fileURLToPath(new URL("../../", import.meta.url)),
): unknown {
	if (isRecord(document) && isRecord(document.config)) {
		const config = selectFields(document.config, configFields);
		if (Array.isArray(config.projects)) {
			config.projects = config.projects.map((project: unknown) =>
				isRecord(project) ? selectFields(project, projectFields) : project,
			);
		}
		document = { ...document, config };
	}
	return sanitizeEvidenceDocument(document, root);
}
