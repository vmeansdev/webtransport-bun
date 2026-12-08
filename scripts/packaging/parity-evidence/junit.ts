import type { ParityCase, ParitySuite } from "./types.ts";

// ---------------------------------------------------------------------------
// Bun's JUnit report

function unescapeXml(value: string): string {
	return value
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&apos;/g, "'")
		.replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(Number(code)))
		.replace(/&amp;/g, "&");
}

function attributes(source: string): Record<string, string> {
	const attrs: Record<string, string> = {};
	for (const match of source.matchAll(/([A-Za-z_:][\w:.-]*)="([^"]*)"/g))
		attrs[match[1] as string] = unescapeXml(match[2] as string);
	return attrs;
}

function seconds(value: string | undefined): number {
	const parsed = Number(value ?? "0");
	return Number.isFinite(parsed) ? Math.round(parsed * 1e6) / 1e3 : 0;
}

/**
 * Parse the report `bun test --reporter=junit` writes: one top-level
 * `<testsuite>` per file, nested `<testsuite>`s per `describe`, and
 * `<testcase>`s that may hold `<skipped/>` or `<failure/>`. A case records its
 * describe chain from the nesting (Bun's own `classname` double-escapes, so it
 * is not used).
 */
export function parseJunit(xml: string): ParitySuite[] {
	const suites: ParitySuite[] = [];
	const describeChain: string[] = [];
	let depth = 0;
	let file: ParitySuite | undefined;
	let open: ParityCase | undefined;
	const tags =
		/<(\/?)(testsuites|testsuite|testcase|skipped|failure|error)\b([^>]*?)(\/?)>/g;
	for (const match of xml.matchAll(tags)) {
		const [, closing, tag, rawAttrs, selfClosing] = match as unknown as [
			string,
			string,
			string,
			string,
			string,
		];
		const attrs = attributes(rawAttrs);
		if (tag === "testsuite") {
			if (closing) {
				depth -= 1;
				if (depth === 0) {
					if (file) suites.push(file);
					file = undefined;
				} else describeChain.pop();
				continue;
			}
			depth += 1;
			if (depth === 1) {
				file = {
					file: attrs.file ?? attrs.name ?? "",
					tests: 0,
					passed: 0,
					failed: 0,
					skipped: 0,
					durationMs: 0,
					cases: [],
				};
			} else describeChain.push(attrs.name ?? "");
			if (selfClosing) {
				depth -= 1;
				if (depth === 0 && file) {
					suites.push(file);
					file = undefined;
				} else describeChain.pop();
			}
			continue;
		}
		if (tag === "testcase") {
			if (closing) {
				open = undefined;
				continue;
			}
			if (!file) throw new Error("junit: <testcase> outside a file suite");
			open = {
				describe: [...describeChain],
				name: attrs.name ?? "",
				status: "passed",
				line: Number(attrs.line ?? 0) || 0,
				durationMs: seconds(attrs.time),
			};
			file.cases.push(open);
			if (selfClosing) open = undefined;
			continue;
		}
		if (closing || !open) continue;
		if (tag === "skipped")
			open.status = attrs.message === "TODO" ? "todo" : "skipped";
		else if (tag === "failure" || tag === "error") open.status = "failed";
	}
	if (depth !== 0) throw new Error("junit: unbalanced <testsuite> elements");
	suites.sort((a, b) => a.file.localeCompare(b.file));
	for (const suite of suites) {
		suite.tests = suite.cases.length;
		suite.passed = suite.cases.filter((c) => c.status === "passed").length;
		suite.failed = suite.cases.filter((c) => c.status === "failed").length;
		suite.skipped = suite.tests - suite.passed - suite.failed;
		// Bun writes time="0" on the file-level element; sum the cases instead.
		suite.durationMs =
			Math.round(suite.cases.reduce((ms, c) => ms + c.durationMs, 0) * 1e3) /
			1e3;
	}
	return suites;
}
