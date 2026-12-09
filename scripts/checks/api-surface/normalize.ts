import { posix } from "node:path";
import ts from "typescript";

const KEPT_TAGS = ["@experimental", "@deprecated", "@internal"] as const;

/**
 * Drop comments except for the stability tags, then whitespace noise: line
 * endings, trailing spaces and blank lines. Indentation is kept so the report
 * reads like the declarations it came from.
 */
export function normalizeDeclaration(text: string): string {
	const source = text.replace(/\r\n?/g, "\n");
	const scanner = ts.createScanner(
		ts.ScriptTarget.Latest,
		false,
		ts.LanguageVariant.Standard,
		source,
	);
	let out = "";
	let last = 0;
	for (
		let token = scanner.scan();
		token !== ts.SyntaxKind.EndOfFileToken;
		token = scanner.scan()
	) {
		if (
			token !== ts.SyntaxKind.SingleLineCommentTrivia &&
			token !== ts.SyntaxKind.MultiLineCommentTrivia
		)
			continue;
		const start = scanner.getTokenStart();
		const comment = scanner.getTokenText();
		out += source.slice(last, start);
		const tags = KEPT_TAGS.filter((tag) =>
			new RegExp(`${tag}(?![\\w-])`).test(comment),
		);
		if (tags.length > 0) out += `/** ${tags.join(" ")} */`;
		else out = out.replace(/[ \t]+$/, "");
		last = scanner.getTokenEnd();
	}
	out += source.slice(last);
	return `${out
		.split("\n")
		.map((line) => line.trimEnd())
		.filter((line) => line.trim() !== "")
		.join("\n")}\n`;
}

const RELATIVE_SPECIFIER =
	/(?:\bfrom\s*|\bimport\s*\(\s*|^\s*import\s+)["'](\.{1,2}\/[^"']+)["']/gm;

/** The emitted file a relative specifier in `fromFile` refers to. */
function resolveSpecifier(fromFile: string, specifier: string): string {
	const target = posix.normalize(
		posix.join(posix.dirname(fromFile), specifier),
	);
	return target.replace(/\.(?:js|ts|mjs|cjs)$/, "").concat(".d.ts");
}

/** `entry` and every emitted file it reaches, entry first, the rest sorted. */
export function reachableFiles(
	files: ReadonlyMap<string, string>,
	entry: string,
): string[] {
	const seen = new Set<string>();
	const queue = [entry];
	while (queue.length > 0) {
		const file = queue.shift() as string;
		if (seen.has(file)) continue;
		const text = files.get(file);
		if (text === undefined)
			throw new Error(`declaration ${file} was not emitted`);
		seen.add(file);
		for (const match of text.matchAll(RELATIVE_SPECIFIER))
			queue.push(resolveSpecifier(file, match[1] as string));
	}
	const rest = [...seen]
		.filter((file) => file !== entry)
		.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
	return [entry, ...rest];
}
