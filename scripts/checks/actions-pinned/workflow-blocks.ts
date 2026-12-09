import { scalar } from "./workflow-files.ts";

export function jobBlocks(
	lines: string[],
): Array<{ name: string; start: number; end: number }> {
	const jobsLine = lines.findIndex((line) => /^jobs:\s*(?:#.*)?$/.test(line));
	if (jobsLine < 0) return [];
	const starts: Array<{ name: string; start: number }> = [];
	for (let index = jobsLine + 1; index < lines.length; index += 1) {
		const line = lines[index] ?? "";
		if (/^\S/.test(line) && line.trim() && !line.trimStart().startsWith("#"))
			break;
		const match = /^ {2}([A-Za-z0-9_-]+):\s*(?:#.*)?$/.exec(line);
		if (match?.[1]) starts.push({ name: match[1], start: index });
	}
	return starts.map((entry, index) => ({
		...entry,
		end: (starts[index + 1]?.start ?? lines.length) - 1,
	}));
}

export type JobBlock = ReturnType<typeof jobBlocks>[number];
export type StepBlock = { start: number; end: number; lines: string[] };

export function stepBlocks(lines: string[], job: JobBlock): StepBlock[] {
	const starts: number[] = [];
	for (let index = job.start; index <= job.end; index += 1) {
		if (/^ {6}-\s+/.test(lines[index] ?? "")) starts.push(index);
	}
	return starts.map((start, index) => {
		const end = (starts[index + 1] ?? job.end + 1) - 1;
		return { start, end, lines: lines.slice(start, end + 1) };
	});
}

export function stepScalar(step: StepBlock, key: string): string | undefined {
	const escaped = key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
	for (let offset = 0; offset < step.lines.length; offset += 1) {
		const prefix = offset === 0 ? "^ {6}-\\s+" : "^ {8}";
		const value = new RegExp(`${prefix}${escaped}:\\s*(.*?)\\s*$`).exec(
			step.lines[offset] ?? "",
		)?.[1];
		if (value !== undefined) return scalar(value);
	}
	return undefined;
}

export function stepSection(
	step: StepBlock,
	section: string,
): Map<string, string> {
	const values = new Map<string, string>();
	const sectionLine = step.lines.findIndex((line) =>
		new RegExp(`^ {8}${section}:\\s*(?:#.*)?$`).test(line),
	);
	if (sectionLine < 0) return values;
	for (let offset = sectionLine + 1; offset < step.lines.length; offset += 1) {
		const line = step.lines[offset] ?? "";
		if (line.trim() && !/^ {10}/.test(line)) break;
		if (line.trimStart().startsWith("#")) continue;
		const entry = /^ {10}([^:\s][^:]*):\s*(.*?)\s*$/.exec(line);
		if (entry?.[1] && entry[2] !== undefined) {
			values.set(scalar(entry[1]), scalar(entry[2]));
		}
	}
	return values;
}

export function jobSection(
	lines: string[],
	job: JobBlock,
	section: string,
): Map<string, string> {
	const values = new Map<string, string>();
	let sectionLine = -1;
	for (let index = job.start; index <= job.end; index += 1) {
		if (new RegExp(`^ {4}${section}:\\s*(?:#.*)?$`).test(lines[index] ?? "")) {
			sectionLine = index;
			break;
		}
	}
	if (sectionLine < 0) return values;
	for (let index = sectionLine + 1; index <= job.end; index += 1) {
		const line = lines[index] ?? "";
		if (line.trim() && !/^ {6}/.test(line)) break;
		if (line.trimStart().startsWith("#")) continue;
		const entry = /^ {6}([^:\s][^:]*):\s*(.*?)\s*$/.exec(line);
		if (entry?.[1] && entry[2] !== undefined) {
			values.set(scalar(entry[1]), scalar(entry[2]));
		}
	}
	return values;
}

export function stepRun(step: StepBlock): string {
	for (let offset = 0; offset < step.lines.length; offset += 1) {
		const line = step.lines[offset] ?? "";
		const match = (
			offset === 0 ? /^ {6}-\s+run:\s*(.*?)\s*$/ : /^ {8}run:\s*(.*?)\s*$/
		).exec(line);
		if (!match) continue;
		const value = match[1] ?? "";
		if (value !== "|" && value !== ">" && value !== "|-" && value !== ">-") {
			return scalar(value);
		}
		const body: string[] = [];
		for (
			let bodyOffset = offset + 1;
			bodyOffset < step.lines.length;
			bodyOffset += 1
		) {
			const bodyLine = step.lines[bodyOffset] ?? "";
			if (bodyLine.trim() && !/^ {10}/.test(bodyLine)) break;
			body.push(bodyLine.startsWith("          ") ? bodyLine.slice(10) : "");
		}
		return body.join("\n");
	}
	return "";
}

export function commandLines(step: StepBlock): string[] {
	return stepRun(step)
		.split(/\r?\n/)
		.map((line) => line.trim())
		.filter((line) => line.length > 0 && !line.startsWith("#"));
}

export function logicalCommands(step: StepBlock): string[] {
	const commands: string[] = [];
	let continued = "";
	for (const line of commandLines(step)) {
		const fragment = line.endsWith("\\") ? line.slice(0, -1).trimEnd() : line;
		continued = continued ? `${continued} ${fragment}` : fragment;
		if (!line.endsWith("\\")) {
			commands.push(continued);
			continued = "";
		}
	}
	if (continued) commands.push(continued);
	return commands;
}

export function usesCanonicalMappingKeys(lines: string[]): boolean {
	return !lines.some((line) => {
		const quotedKey =
			/^\s*(?:-\s*)?(?:"(?:[^"\\]|\\.)*"|'(?:[^']|'')*')\s*:/.test(line);
		const explicitKey = /^\s*\?\s+/.test(line);
		const mergeKey = /^\s*<<\s*:/.test(line);
		const decoratedKey = /^\s*(?:-\s*)?(?:(?:!\S+|&\S+)\s+)+.+\s*:/.test(line);
		const aliasedKey = /^\s*(?:-\s*)?\*\S+\s*:/.test(line);
		return quotedKey || explicitKey || mergeKey || decoratedKey || aliasedKey;
	});
}

export function hasExactCommands(
	actual: string[],
	expected: readonly string[],
): boolean {
	return (
		actual.length === expected.length &&
		expected.every((command, index) => actual[index] === command)
	);
}

export function hasExactEntries(
	actual: Map<string, string>,
	expected: ReadonlyArray<readonly [string, string]>,
): boolean {
	return (
		actual.size === expected.length &&
		expected.every(([key, value]) => actual.get(key) === value)
	);
}

export function jobScalar(lines: string[], job: JobBlock, key: string): string {
	const escaped = key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
	for (let index = job.start; index <= job.end; index += 1) {
		const value = new RegExp(`^ {4}${escaped}:\\s*(.*?)\\s*$`).exec(
			lines[index] ?? "",
		)?.[1];
		if (value === undefined) continue;
		if (value !== "|" && value !== ">" && value !== "|-" && value !== ">-") {
			return scalar(value);
		}
		const body: string[] = [];
		for (let offset = index + 1; offset <= job.end; offset += 1) {
			const line = lines[offset] ?? "";
			if (line.trim() && !/^ {6}/.test(line)) break;
			if (line.trimStart().startsWith("#")) continue;
			body.push(line.startsWith("      ") ? line.slice(6) : "");
		}
		return body.join("\n");
	}
	return "";
}

export function workflowTriggerBlock(
	lines: string[],
	trigger: string,
): string[] {
	const start = lines.findIndex((line) =>
		new RegExp(`^ {2}${trigger}:\\s*(?:#.*)?$`).test(line),
	);
	if (start < 0) return [];
	let end = lines.length;
	for (let index = start + 1; index < lines.length; index += 1) {
		const line = lines[index] ?? "";
		if (line.trim() && !/^ {4}/.test(line)) {
			end = index;
			break;
		}
	}
	return lines.slice(start, end);
}

export function hasPermission(
	block: string[],
	scope: string,
	access: string,
): boolean {
	return block.some((line) =>
		new RegExp(`^\\s{4,}${scope}:\\s*["']?${access}["']?(?:\\s+#.*)?$`).test(
			line,
		),
	);
}
