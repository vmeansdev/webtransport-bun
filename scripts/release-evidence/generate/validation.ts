import { headCommit, requiredRecordFields } from "./context.ts";

export type Platform = {
	os: string;
	arch: string;
	runtime: string;
};

export type Toolchain = {
	name: string;
	version: string;
};

export type CommandRecord = {
	schemaVersion: 1;
	kind: "command";
	name: string;
	commit: string;
	platform: Platform;
	toolchain: Toolchain;
	command: string[];
	exitCode: number;
	startedAt: string;
	finishedAt: string;
	artifactSha256: string;
};

export type SummaryRecord = {
	schemaVersion: 1;
	kind: "summary";
	commit: string;
	generatedAt: string;
	recordCount: number;
	records: Array<{
		name: string;
		path: string;
		artifactSha256: string;
	}>;
};

export function fail(message: string): never {
	throw new Error(message);
}

export function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isIsoTimestamp(value: unknown): value is string {
	if (typeof value !== "string") {
		return false;
	}
	const parsed = Date.parse(value);
	return Number.isFinite(parsed) && new Date(parsed).toISOString() === value;
}

export function isSha256(value: unknown): value is string {
	return typeof value === "string" && /^[a-f0-9]{64}$/u.test(value);
}

export function assertString(
	value: unknown,
	field: string,
): asserts value is string {
	if (typeof value !== "string" || value.length === 0) {
		fail(`Expected ${field} to be a non-empty string`);
	}
}

export function validatePlatform(value: unknown): Platform {
	if (!isObject(value)) {
		fail("Expected platform to be an object");
	}
	assertString(value.os, "platform.os");
	assertString(value.arch, "platform.arch");
	assertString(value.runtime, "platform.runtime");
	return {
		os: value.os,
		arch: value.arch,
		runtime: value.runtime,
	};
}

export function validateToolchain(value: unknown): Toolchain {
	if (!isObject(value)) {
		fail("Expected toolchain to be an object");
	}
	assertString(value.name, "toolchain.name");
	assertString(value.version, "toolchain.version");
	return {
		name: value.name,
		version: value.version,
	};
}

export function validateCommand(value: unknown): string[] {
	if (!Array.isArray(value) || value.length === 0) {
		fail("Expected command to be a non-empty string array");
	}
	for (const [index, part] of value.entries()) {
		assertString(part, `command[${index}]`);
	}
	return [...value];
}

export function validateCommandRecord(value: unknown): CommandRecord {
	if (!isObject(value)) {
		fail("Expected command record to be an object");
	}
	for (const field of requiredRecordFields) {
		if (!(field in value)) {
			fail(`Missing required field: ${field}`);
		}
	}
	if (value.schemaVersion !== 1) {
		fail("Expected schemaVersion to equal 1");
	}
	if (value.kind !== "command") {
		fail('Expected kind to equal "command"');
	}
	assertString(value.name, "name");
	assertString(value.commit, "commit");
	if (value.commit !== headCommit) {
		fail(`Commit ${value.commit} does not match HEAD ${headCommit}`);
	}
	const platform = validatePlatform(value.platform);
	const toolchain = validateToolchain(value.toolchain);
	const command = validateCommand(value.command);
	if (typeof value.exitCode !== "number" || !Number.isInteger(value.exitCode)) {
		fail("Expected exitCode to be an integer");
	}
	if (!isIsoTimestamp(value.startedAt)) {
		fail("Expected startedAt to be an ISO-8601 timestamp");
	}
	if (!isIsoTimestamp(value.finishedAt)) {
		fail("Expected finishedAt to be an ISO-8601 timestamp");
	}
	if (Date.parse(value.finishedAt) < Date.parse(value.startedAt)) {
		fail("Expected finishedAt to be greater than or equal to startedAt");
	}
	if (!isSha256(value.artifactSha256)) {
		fail("Expected artifactSha256 to be a lowercase hex sha256");
	}
	return {
		schemaVersion: 1,
		kind: "command",
		name: value.name,
		commit: value.commit,
		platform,
		toolchain,
		command,
		exitCode: value.exitCode,
		startedAt: value.startedAt,
		finishedAt: value.finishedAt,
		artifactSha256: value.artifactSha256,
	};
}

export function validateSummaryRecord(value: unknown): SummaryRecord {
	if (!isObject(value)) {
		fail("Expected summary record to be an object");
	}
	if (value.schemaVersion !== 1) {
		fail("Expected summary schemaVersion to equal 1");
	}
	if (value.kind !== "summary") {
		fail('Expected summary kind to equal "summary"');
	}
	assertString(value.commit, "commit");
	if (value.commit !== headCommit) {
		fail(`Summary commit ${value.commit} does not match HEAD ${headCommit}`);
	}
	if (!isIsoTimestamp(value.generatedAt)) {
		fail("Expected generatedAt to be an ISO-8601 timestamp");
	}
	if (
		typeof value.recordCount !== "number" ||
		!Number.isInteger(value.recordCount) ||
		value.recordCount < 0
	) {
		fail("Expected recordCount to be a non-negative integer");
	}
	if (!Array.isArray(value.records)) {
		fail("Expected records to be an array");
	}
	const records = value.records.map((record, index) => {
		if (!isObject(record)) {
			fail(`Expected records[${index}] to be an object`);
		}
		assertString(record.name, `records[${index}].name`);
		assertString(record.path, `records[${index}].path`);
		if (!/^(commands\/)?[A-Za-z0-9._-]+\.json$/u.test(record.path)) {
			fail(`Expected records[${index}].path to stay under commands/`);
		}
		if (!isSha256(record.artifactSha256)) {
			fail(`Expected records[${index}].artifactSha256 to be sha256`);
		}
		return {
			name: record.name,
			path: record.path,
			artifactSha256: record.artifactSha256,
		};
	});
	if (records.length !== value.recordCount) {
		fail("Expected recordCount to match records.length");
	}
	return {
		schemaVersion: 1,
		kind: "summary",
		commit: value.commit,
		generatedAt: value.generatedAt,
		recordCount: value.recordCount,
		records,
	};
}
