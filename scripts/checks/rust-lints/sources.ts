import { dirname } from "node:path";
import {
	exists,
	firstPartyFiles,
	POLICY_PATH,
	type Policy,
	read,
	report,
} from "./context.ts";
import { manifestPaths } from "./manifests.ts";
import { effectiveMetas, findAttributes, type Meta } from "./rust-attrs.ts";

export type SourceStats = { files: number; expects: number; ignored: number };

const REASON = /^reason\s*=\s*"(?:[^"\\]|\\.)*\S(?:[^"\\]|\\.)*"$/;

function checkMeta(
	meta: Meta,
	where: string,
	after: string,
	file: string,
	stats: SourceStats,
	seenIgnores: Set<string>,
	policy: Policy,
): void {
	const name = meta.path.replace(/^(?:core|std)::prelude::\w+::/, "");
	if (name === "allow" || name === "warn") {
		report(
			where,
			`#[${name}(${meta.args?.join(", ") ?? ""})] lowers a lint level; fix the code or use #[expect(lint, reason = "...")] with a ledger row`,
		);
	} else if (name === "expect" && meta.args) {
		stats.expects++;
		const lints = meta.args.filter((a) => !a.startsWith("reason"));
		if (!meta.args.some((a) => REASON.test(a)) || lints.length === 0)
			report(
				where,
				`#[expect(${meta.args.join(", ")})] needs at least one lint and a non-empty reason = "..."`,
			);
	} else if (name === "ignore") {
		const fn = /\bfn\s+([A-Za-z_]\w*)/.exec(after)?.[1] ?? "?";
		const key = `${file}::${fn}`;
		stats.ignored++;
		seenIgnores.add(key);
		if (!(key in policy.ignoredTests))
			report(
				where,
				`#[ignore] on ${fn} is not in the reviewed ignoredTests allowlist in ${POLICY_PATH}; run the test or add it there with a reason`,
			);
	}
}

export function checkSources(policy: Policy): SourceStats {
	const crateDirs = manifestPaths()
		.map((p) => dirname(p))
		.filter((d) => d !== ".");
	const files = firstPartyFiles().filter(
		(p) => p.endsWith(".rs") && crateDirs.some((d) => p.startsWith(`${d}/`)),
	);
	const stats: SourceStats = { files: files.length, expects: 0, ignored: 0 };
	const seenIgnores = new Set<string>();
	const forbids = new Set<string>();
	for (const file of files) {
		const src = read(file);
		for (const attr of findAttributes(src)) {
			const where = `${file}:${attr.line}`;
			if (attr.inner && /^forbid\(\s*unsafe_code\s*\)$/.test(attr.body))
				forbids.add(file);
			const after = src.slice(attr.end, attr.end + 2000);
			for (const meta of effectiveMetas(attr.body))
				checkMeta(meta, where, after, file, stats, seenIgnores, policy);
		}
	}
	for (const key of Object.keys(policy.ignoredTests))
		if (!seenIgnores.has(key))
			report(
				POLICY_PATH,
				`ignoredTests lists ${key}, which is no longer ignored; remove the entry`,
			);
	for (const file of policy.forbidUnsafeCode)
		if (!exists(file) || !forbids.has(file))
			report(
				file,
				`lost #![forbid(unsafe_code)], a stronger rule pinned in ${POLICY_PATH}`,
			);
	return stats;
}
