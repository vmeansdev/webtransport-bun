import { join, resolve } from "node:path";
import {
	DEFAULT_ROOT,
	MANIFEST_RELATIVE_PATH,
} from "../../release-evidence-lib.ts";

export type Args = {
	command: string;
	values: Map<string, string[]>;
	flags: Set<string>;
};

export const BOOLEAN_FLAGS = new Set([
	"--bundle",
	"--redact-host-paths",
	"--execute",
	"--create-prerelease",
	"--from-release",
	"--reset",
	"--json",
	"--require-ready",
	"--integrity-only",
]);

export class UsageError extends Error {}

export function parseArgs(argv: string[]): Args {
	const [command = "", ...rest] = argv;
	const values = new Map<string, string[]>();
	const flags = new Set<string>();
	for (let index = 0; index < rest.length; index += 1) {
		const arg = rest[index] as string;
		if (!arg.startsWith("--"))
			throw new UsageError(`unexpected argument ${arg}`);
		if (BOOLEAN_FLAGS.has(arg)) {
			flags.add(arg);
			continue;
		}
		const value = rest[index + 1];
		if (value === undefined || value.startsWith("--"))
			throw new UsageError(`${arg} needs a value`);
		index += 1;
		values.set(arg, [...(values.get(arg) ?? []), value]);
	}
	return { command, values, flags };
}

export function one(args: Args, name: string): string | undefined {
	const list = args.values.get(name);
	if (!list) return undefined;
	if (list.length > 1) throw new UsageError(`${name} may be given once`);
	return list[0];
}

export function many(args: Args, name: string): string[] {
	return args.values.get(name) ?? [];
}

export function required(args: Args, name: string): string {
	const value = one(args, name);
	if (!value) throw new UsageError(`${name} is required`);
	return value;
}

export function rootOf(args: Args): string {
	return resolve(one(args, "--root") ?? DEFAULT_ROOT);
}

export function manifestPath(root: string): string {
	return join(root, MANIFEST_RELATIVE_PATH);
}

export function defaultAssetsDir(root: string): string {
	return join(root, ".release-evidence", "assets");
}

export function log(message: string): void {
	console.log(`release-evidence: ${message}`);
}
