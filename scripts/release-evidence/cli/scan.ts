import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
	CONTENT_SCHEMA_NAMES,
	contentProblems,
} from "../../release-evidence-content.ts";
import { scrubFile } from "../../release-evidence-lib.ts";
import { type Args, log, many, required, UsageError } from "./args.ts";

// --------------------------------------------------------------------------- main

// --------------------------------------------------------------------------- scan

/**
 * Release files published outside `upload` (the release job attaches the
 * interop report and the parity record to every release) get the same
 * pre-publication gate: the privacy re-scan and the content allowlist of the
 * named schema, on the exact bytes, refusing on any problem.
 */
export function scanCommand(args: Args): void {
	const schema = required(args, "--schema");
	if (!CONTENT_SCHEMA_NAMES.has(schema))
		throw new UsageError(`unknown content schema ${schema}`);
	const inputs = many(args, "--input");
	if (inputs.length === 0)
		throw new UsageError("at least one --input is required");
	const files: string[] = [];
	const walk = (path: string): void => {
		if (lstatSync(path).isDirectory())
			for (const name of readdirSync(path).sort()) walk(join(path, name));
		else files.push(path);
	};
	for (const input of inputs) walk(resolve(input));
	if (files.length === 0) throw new Error("no files to scan");
	const problems: string[] = [];
	for (const path of files) {
		const name = basename(path);
		const data = new Uint8Array(readFileSync(path));
		const privacy = scrubFile(name, data, {
			repoRoots: [],
			redactHostPaths: false,
			forbiddenLiterals: [],
		});
		if (!privacy.ok)
			problems.push(
				...privacy.problems.map((p) => `${name}: privacy scan: ${p}`),
			);
		problems.push(
			...contentProblems([{ name, data }], [{ match: name, schema }]),
		);
	}
	if (problems.length > 0)
		throw new Error(`refusing to publish:\n - ${problems.join("\n - ")}`);
	log(`scanned ${files.length} file(s): clean`);
}
