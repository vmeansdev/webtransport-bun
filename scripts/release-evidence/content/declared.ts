import { JSON_SCHEMAS, TEXT_SCHEMAS } from "./registry.ts";
import { schemaProblems } from "./validate.ts";

export type DeclaredFile = { match: string; schema: string };

/** Glob (`*` within a segment, `**` across segments) matched against the
 * member name, anchored at a path-segment boundary at the start. */
export function globToRegExp(glob: string): RegExp {
	let pattern = "";
	for (let i = 0; i < glob.length; i += 1) {
		const char = glob[i] as string;
		if (char === "*" && glob[i + 1] === "*") {
			pattern += ".*";
			i += 1;
		} else if (char === "*") pattern += "[^/]*";
		else pattern += char.replace(/[.+?^${}()|[\]\\]/g, "\\$&");
	}
	return new RegExp(`(?:^|/)${pattern}$`);
}

export type ContentMember = { name: string; data: Uint8Array };

/** Allowlist check of a bundle's members against the files its proof kind
 * declares. Every member must match exactly one declared file and satisfy
 * its schema. */
export function contentProblems(
	members: ContentMember[],
	declared: readonly DeclaredFile[],
): string[] {
	const problems: string[] = [];
	const rules = declared.map((file) => ({
		...file,
		regexp: globToRegExp(file.match),
	}));
	for (const member of members) {
		const matching = rules.filter((rule) => rule.regexp.test(member.name));
		if (matching.length !== 1) {
			problems.push(
				`${member.name}: ${matching.length === 0 ? "not a file this proof kind may contain (refused)" : "matches more than one declared file"}`,
			);
			continue;
		}
		const rule = matching[0] as (typeof rules)[number];
		let decoded: string;
		try {
			decoded = new TextDecoder("utf-8", { fatal: true }).decode(member.data);
		} catch {
			problems.push(`${member.name}: not UTF-8 text`);
			continue;
		}
		const textSchema = TEXT_SCHEMAS[rule.schema];
		if (textSchema) {
			if (decoded.length > textSchema.maxBytes)
				problems.push(`${member.name}: too large`);
			for (const [index, line] of decoded.split(/\r?\n/).entries()) {
				if (!textSchema.line.test(line)) {
					problems.push(
						`${member.name}:${index + 1}: line outside the ${rule.schema} grammar`,
					);
					break;
				}
			}
			continue;
		}
		const schema = JSON_SCHEMAS[rule.schema];
		if (!schema) {
			problems.push(`${member.name}: unknown content schema ${rule.schema}`);
			continue;
		}
		let document: unknown;
		try {
			document = JSON.parse(decoded);
		} catch {
			problems.push(`${member.name}: invalid JSON`);
			continue;
		}
		for (const problem of schemaProblems(document, schema).slice(0, 20))
			problems.push(
				`${member.name}${problem.startsWith("/") ? "" : " "}${problem}`,
			);
	}
	return problems;
}
