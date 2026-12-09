// docs/SPEC.md "Experimental surfaces" and the `@experimental` TSDoc tags in
// the emitted declarations are two statements of one fact: what may change in
// a 1.x minor. Each must cover the other, or a user reading one is misled.

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
	emitDeclarations,
	experimentalTags,
} from "../../../../scripts/declarations-lib.ts";

const specPath = fileURLToPath(
	new URL("../../../../docs/SPEC.md", import.meta.url),
);
const tsconfigPath = fileURLToPath(
	new URL("../../tsconfig.build.json", import.meta.url),
);

/** Backticked names in the first column of the Experimental surfaces table. */
function experimentalTableNames(spec: string): string[] {
	const start = spec.indexOf("\n## Experimental surfaces\n");
	if (start < 0)
		throw new Error("SPEC.md has no Experimental surfaces section");
	const end = spec.indexOf("\n## ", start + 1);
	const rows = spec
		.slice(start, end < 0 ? undefined : end)
		.split("\n")
		.filter((line) => line.startsWith("| ") && !line.startsWith("| Surface"));
	const names: string[] = [];
	for (const row of rows) {
		const firstCell = row.split(" | ")[0] ?? "";
		for (const [, token] of firstCell.matchAll(/`([^`]+)`/g)) {
			const name = (token ?? "").replace(/\(\)$/, "");
			// Environment variables, error-code literals and subpaths are not
			// declarations, so no TSDoc tag can carry them.
			if (/^[A-Z][A-Z0-9_]*\*?$/.test(name) || /^\.?\//.test(name)) continue;
			names.push(name);
		}
	}
	return names;
}

function matches(pattern: string, name: string): boolean {
	return pattern.endsWith("*")
		? name.startsWith(pattern.slice(0, -1))
		: pattern === name;
}

describe("experimental markers", () => {
	const tableNames = experimentalTableNames(readFileSync(specPath, "utf8"));
	const tags = experimentalTags(emitDeclarations(tsconfigPath));

	const covers = (pattern: string, tag: (typeof tags)[number]) => {
		const [owner, member] = pattern.includes(".")
			? pattern.split(".", 2)
			: [undefined, pattern];
		if (owner !== undefined)
			return tag.owner === owner && matches(member ?? "", tag.name);
		return (
			matches(pattern, tag.name) ||
			(tag.name === "constructor" && tag.owner === pattern)
		);
	};

	test("the table names something", () => {
		expect(tableNames.length).toBeGreaterThan(20);
		expect(tags.length).toBeGreaterThan(20);
	});

	test("every name in SPEC's Experimental table is tagged @experimental", () => {
		const untagged = tableNames.filter(
			(name) =>
				!tags.some(
					(tag) =>
						covers(name, tag) || (!name.includes(".") && tag.owner === name),
				),
		);
		expect(untagged).toEqual([]);
	});

	test("every @experimental declaration is listed in SPEC's Experimental table", () => {
		const unlisted = tags
			.filter((tag) => !tableNames.some((name) => covers(name, tag)))
			.map(
				(tag) => `${tag.file}: ${tag.owner ? `${tag.owner}.` : ""}${tag.name}`,
			);
		expect(unlisted).toEqual([]);
	});
});
