import { expect, test } from "bun:test";
import { mergeLcov } from "../../../../scripts/lcov-merge.ts";

function record(source: string, hits: number, functions: number) {
	return [
		"TN:",
		`SF:${source}`,
		`FNF:${functions}`,
		`FNH:${functions}`,
		`DA:1,${hits}`,
		"LF:1",
		"LH:1",
		"end_of_record",
	].join("\n");
}

test("merges absolute and relative project sources and drops whole external fixture records", () => {
	const root = "/work/checkout";
	const source = "packages/a.ts";
	const reports = [
		[
			record(`${root}/${source}`, 2, 1),
			record("../../tmp/fixture/packages/a.ts", 99, 99),
			record("/work/checkout-copy/packages/a.ts", 99, 99),
			record("C:\\runner\\fixture\\a.ts", 99, 99),
		].join("\n"),
		record("./src/../a.ts", 3, 2),
	];
	expect(mergeLcov(reports, root, `${root}/packages`)).toBe(
		`${record(source, 5, 2)}\n`,
	);
});

test("uses the producer's Windows checkout and emits slash-separated LCOV paths", () => {
	const root = "C:\\work\\checkout";
	const raw = [
		record("C:\\work\\checkout\\packages\\a.ts", 2, 1),
		record("c:/work/checkout/packages/./a.ts", 3, 2),
		record("..\\fixture\\packages\\a.ts", 99, 99),
		record("D:\\fixture\\packages\\a.ts", 99, 99),
		record("\\\\runner\\share\\packages\\a.ts", 99, 99),
	]
		.join("\n")
		.replaceAll("\n", "\r\n");
	expect(mergeLcov([raw], root)).toBe(`${record("packages/a.ts", 5, 2)}\n`);
});
