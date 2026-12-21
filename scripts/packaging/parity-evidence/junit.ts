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
	const attrs: Record<string, string> = Object.create(null);
	const pair = /\s+([A-Za-z_:][\w:.-]*)=(?:"([^"]*)"|'([^']*)')/gy;
	let i = 0;
	while (i < source.length) {
		pair.lastIndex = i;
		const match = pair.exec(source);
		if (!match) {
			if (!source.slice(i).trim()) break;
			throw new Error("junit: malformed attributes");
		}
		const key = match[1] as string;
		if (Object.hasOwn(attrs, key))
			throw new Error("junit: duplicate attribute");
		attrs[key] = unescapeXml(match[2] ?? match[3] ?? "");
		i = pair.lastIndex;
	}
	return attrs;
}

function seconds(value: string | undefined): number {
	const parsed = Number(value ?? "0");
	return Number.isFinite(parsed) ? Math.round(parsed * 1e6) / 1e3 : 0;
}

type Counts = { tests: number; skipped: number; failures: number };
type Frame = Counts & { tag: string; attrs: Record<string, string> };

function verifyCounts(frame: Frame) {
	for (const key of ["tests", "failures", "skipped"] as const) {
		const declared = frame.attrs[key];
		if (declared !== undefined && String(frame[key]) !== declared)
			throw new Error(`junit: contradictory ${key} count`);
	}
	if (frame.attrs.errors !== undefined && frame.attrs.errors !== "0")
		throw new Error("junit: reported errors");
}

/** Parse only Bun's JUnit dialect. Count case outcomes independently at
 * each level before accepting any suite or reporting aggregate results. */
export function parseJunit(
	xml: string,
	requireFileCounts = false,
): ParitySuite[] {
	const suites: ParitySuite[] = [];
	const names = new Set<string>();
	const stack: Frame[] = [];
	let file: ParitySuite | undefined;
	let open: ParityCase | undefined;
	let root = false;
	const top = () => stack[stack.length - 1];
	function end(tag: string) {
		const frame = stack.pop();
		if (!frame || tag !== frame.tag)
			throw new Error("junit: unbalanced element");
		if (tag === "testcase" && open) {
			frame.tests = 1;
			frame.failures = Number(open.status === "failed");
			frame.skipped = Number(
				open.status === "skipped" || open.status === "todo",
			);
			open = undefined;
		} else if (tag === "testsuite" || tag === "testsuites") {
			verifyCounts(frame);
			if (tag === "testsuite" && stack.length === 1 && file) {
				file.tests = frame.tests;
				file.failed = frame.failures;
				file.skipped = frame.skipped;
				file.passed = file.tests - file.failed - file.skipped;
				file.durationMs =
					Math.round(
						file.cases.reduce((ms, c) => ms + c.durationMs, 0) * 1000,
					) / 1000;
				suites.push(file);
				file = undefined;
			}
		}
		const parent = top();
		if (parent) {
			parent.tests += frame.tests;
			parent.skipped += frame.skipped;
			parent.failures += frame.failures;
		}
	}
	const body = xml.replace(/^\s*<\?xml\s+[^<>]*\?>/, "");
	const pattern = /<(\/?)([a-z]+)\b([^<>]*?)(\/?)>/g;
	let offset = 0;
	for (const match of body.matchAll(pattern)) {
		const [, closing, tag, raw, selfClosing] = match as unknown as [
			string,
			string,
			string,
			string,
			string,
		];
		const parent = top()?.tag;
		if (
			body.slice(offset, match.index).trim() &&
			parent !== "failure" &&
			parent !== "error"
		)
			throw new Error("junit: unexpected text");
		offset = match.index + match[0].length;
		if (closing) {
			if (raw.trim() || selfClosing)
				throw new Error("junit: malformed closing tag");
			end(tag);
			continue;
		}
		const attrs = attributes(raw);
		if (tag === "testsuites") {
			if (root || parent) throw new Error("junit: duplicate root");
			root = true;
		} else if (tag === "testsuite") {
			if (parent === "testsuites") {
				if (!attrs.file || names.has(attrs.file))
					throw new Error("junit: missing or duplicate file");
				names.add(attrs.file);
				if (
					requireFileCounts &&
					["tests", "failures", "skipped"].some((k) => attrs[k] === undefined)
				)
					throw new Error("junit: missing file counts");
				file = {
					file: attrs.file,
					tests: 0,
					passed: 0,
					failed: 0,
					skipped: 0,
					durationMs: 0,
					cases: [],
				};
			} else if (parent !== "testsuite")
				throw new Error("junit: unbalanced suite");
		} else if (tag === "properties") {
			// Bun emits CI and commit metadata under the file suite on Actions.
			if (parent !== "testsuite")
				throw new Error("junit: misplaced properties");
		} else if (tag === "property") {
			if (
				parent !== "properties" ||
				!selfClosing ||
				!attrs.name ||
				attrs.value === undefined
			)
				throw new Error("junit: invalid property");
		} else if (tag === "testcase") {
			if (!file || parent !== "testsuite")
				throw new Error("junit: unbalanced testcase");
			open = {
				describe: stack.slice(2).map((f) => f.attrs.name ?? ""),
				name: attrs.name ?? "",
				status: "passed",
				line: Number(attrs.line ?? 0) || 0,
				durationMs: seconds(attrs.time),
			};
			file.cases.push(open);
		} else if (tag === "failure" || tag === "error" || tag === "skipped") {
			if (!open || parent !== "testcase" || open.status !== "passed")
				throw new Error("junit: invalid or repeated case outcome");
			open.status =
				tag !== "skipped"
					? "failed"
					: attrs.message === "TODO"
						? "todo"
						: "skipped";
		} else throw new Error("junit: unexpected element");
		stack.push({ tag, attrs, tests: 0, skipped: 0, failures: 0 });
		if (selfClosing) end(tag);
	}
	if (!root || stack.length || body.slice(offset).trim())
		throw new Error("junit: unbalanced document");
	return suites.sort((a, b) => a.file.localeCompare(b.file));
}
