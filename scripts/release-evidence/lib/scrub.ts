import { existsSync, lstatSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
	containsForbiddenLiteral,
	encodedPayloadReason,
	findEncodedPayloadViolations,
	findEnvironmentDumpViolations,
	findPrivacyViolations,
	findTextPrivacyViolations,
	REDACTED_VALUE,
	REPO_ROOT_PLACEHOLDER,
	unsafeStringReason,
	unsafeTextLineReason,
} from "../../../tools/interop/evidence-privacy.ts";
import type { BundleMember } from "./bundle.ts";

// ---------------------------------------------------------------------------
// Privacy scrubbing

export type ScrubOptions = {
	/** Absolute checkout paths rewritten to `<repo>` before any check. */
	repoRoots: string[];
	/** Replace remaining host paths with a fixed marker instead of refusing. */
	redactHostPaths: boolean;
	/** Literals (operator login, hostname) that must not appear at all. */
	forbiddenLiterals: string[];
};

export type ScrubResult =
	| { ok: true; data: Uint8Array }
	| { ok: false; problems: string[] };

const REFUSE_ALWAYS = new Set([
	"credential-shaped value",
	"credential-shaped property name",
	"environment dump",
]);

function isRefuseAlways(reason: string): boolean {
	return (
		reason.startsWith("encoded payload") ||
		REFUSE_ALWAYS.has(reason) ||
		reason.startsWith("property name is a credential")
	);
}

function rerootString(value: string, roots: string[]): string {
	let out = value;
	for (const root of roots) {
		if (root.length === 0) continue;
		out = out.replaceAll(root, REPO_ROOT_PLACEHOLDER);
		const forward = root.replaceAll("\\", "/");
		if (forward !== root) out = out.replaceAll(forward, REPO_ROOT_PLACEHOLDER);
	}
	return out;
}

function mapStrings(node: unknown, fn: (value: string) => string): unknown {
	if (typeof node === "string") return fn(node);
	if (Array.isArray(node)) return node.map((entry) => mapStrings(entry, fn));
	if (node === null || typeof node !== "object") return node;
	const result: Record<string, unknown> = Object.create(null);
	for (const [key, entry] of Object.entries(node))
		result[fn(key)] = mapStrings(entry, fn);
	return result;
}

function looksBinary(data: Uint8Array): boolean {
	const window = data.subarray(0, 8192);
	return window.includes(0);
}

function redactTextLine(line: string): string {
	if (unsafeTextLineReason(line) === undefined) return line;
	const redacted = line
		.split(/(\s+)/)
		.map((token) =>
			/^\s+$/.test(token) ||
			(unsafeTextLineReason(token) === undefined &&
				unsafeStringReason(token) === undefined)
				? token
				: REDACTED_VALUE,
		)
		.join("");
	return unsafeTextLineReason(redacted) === undefined
		? redacted
		: REDACTED_VALUE;
}

/**
 * Scrub one evidence file. Repository paths become `<repo>`; credentials,
 * credential-shaped keys, environment dumps and forbidden literals are always
 * refused; any other host path is refused unless `redactHostPaths` is set, in
 * which case it is replaced by a fixed marker. Diagnostics never echo values.
 */
export function scrubFile(
	name: string,
	data: Uint8Array,
	options: ScrubOptions,
): ScrubResult {
	const problems: string[] = [];
	if (looksBinary(data))
		return {
			ok: false,
			problems: [`${name}: binary file cannot be privacy-scanned`],
		};
	let text: string;
	try {
		text = new TextDecoder("utf-8", { fatal: true }).decode(data);
	} catch {
		return { ok: false, problems: [`${name}: not valid UTF-8`] };
	}
	if (containsForbiddenLiteral(text, options.forbiddenLiterals))
		problems.push(
			`${name}: contains a forbidden identifier (operator login or hostname)`,
		);

	if (name.endsWith(".json")) {
		let document: unknown;
		try {
			document = JSON.parse(text);
		} catch {
			return { ok: false, problems: [...problems, `${name}: invalid JSON`] };
		}
		let scrubbed = mapStrings(document, (value) =>
			rerootString(value, options.repoRoots),
		);
		const firstPass = [
			...findPrivacyViolations(scrubbed),
			...findEnvironmentDumpViolations(scrubbed),
			...findEncodedPayloadViolations(scrubbed, options.forbiddenLiterals),
		];
		for (const violation of firstPass) {
			if (isRefuseAlways(violation.reason) || !options.redactHostPaths)
				problems.push(`${name}${violation.pointer}: ${violation.reason}`);
		}
		if (problems.length > 0) return { ok: false, problems };
		if (options.redactHostPaths)
			scrubbed = mapStrings(scrubbed, (value) =>
				unsafeStringReason(value) ? REDACTED_VALUE : value,
			);
		const remaining = [
			...findPrivacyViolations(scrubbed),
			...findEnvironmentDumpViolations(scrubbed),
		];
		if (remaining.length > 0)
			return {
				ok: false,
				problems: remaining.map(
					(v) => `${name}${v.pointer}: ${v.reason} survived redaction`,
				),
			};
		return {
			ok: true,
			data: new TextEncoder().encode(`${JSON.stringify(scrubbed, null, 2)}\n`),
		};
	}

	const rerooted = rerootString(text, options.repoRoots);
	for (const violation of findTextPrivacyViolations(rerooted)) {
		if (isRefuseAlways(violation.reason) || !options.redactHostPaths)
			problems.push(`${name}:${violation.line}: ${violation.reason}`);
	}
	// The whole text, not line by line: encodings are routinely wrapped.
	const encoded = encodedPayloadReason(rerooted, options.forbiddenLiterals);
	if (encoded) problems.push(`${name}: ${encoded}`);
	if (problems.length > 0) return { ok: false, problems };
	const output = options.redactHostPaths
		? rerooted.split("\n").map(redactTextLine).join("\n")
		: rerooted;
	const remaining = findTextPrivacyViolations(output);
	if (remaining.length > 0)
		return {
			ok: false,
			problems: remaining.map(
				(v) => `${name}:${v.line}: ${v.reason} survived redaction`,
			),
		};
	return { ok: true, data: new TextEncoder().encode(output) };
}

/** Collect input files; directories are walked, symlinks and specials refused. */
export function collectInputs(inputs: string[]): BundleMember[] {
	const members: BundleMember[] = [];
	const seen = new Set<string>();
	const add = (name: string, path: string) => {
		if (seen.has(name))
			throw new Error(`two inputs map to the same bundle name ${name}`);
		seen.add(name);
		members.push({ name, data: new Uint8Array(readFileSync(path)) });
	};
	const walk = (dir: string, prefix: string) => {
		for (const entry of readdirSync(dir).sort()) {
			const path = join(dir, entry);
			const stat = lstatSync(path);
			const name = `${prefix}/${entry}`;
			if (stat.isSymbolicLink())
				throw new Error(`refusing symlink in evidence input: ${name}`);
			if (stat.isDirectory()) walk(path, name);
			else if (stat.isFile()) add(name, path);
			else
				throw new Error(`refusing non-regular file in evidence input: ${name}`);
		}
	};
	for (const input of inputs) {
		if (!existsSync(input))
			throw new Error(`evidence input does not exist: ${basename(input)}`);
		const stat = lstatSync(input);
		if (stat.isSymbolicLink())
			throw new Error(`refusing symlinked evidence input: ${basename(input)}`);
		const base = basename(resolve(input)).replace(/^\.+/, "") || "input";
		if (stat.isDirectory()) walk(input, base);
		else if (stat.isFile()) add(base, input);
		else
			throw new Error(
				`refusing non-regular evidence input: ${basename(input)}`,
			);
	}
	if (members.length === 0) throw new Error("evidence inputs contain no files");
	return members;
}
