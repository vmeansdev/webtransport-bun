#!/usr/bin/env bun
/**
 * Keeps the promise of the stable C header: within a major version, a program
 * built against an older one still works. It compares webtransport.h with the
 * frozen copy in crates/ffi/abi. New functions, constants, structs and fields
 * at the end of a struct that carries its size are fine; nothing else changes.
 *
 * `--freeze` takes the current header as the promise, once the check passes.
 * `--frozen` fails if there is no promise yet; a stable release asks for it.
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

export interface Abi {
	functions: Map<string, string>;
	constants: Map<string, string>;
	types: Map<string, string>;
	/** Fields in order, as `type name`. */
	structs: Map<string, string[]>;
	/** Structs whose size the caller says, so that they can grow. */
	sized: Set<string>;
}

/** Declarations as a compiler that knows no Safe C sees them. */
function plain(text: string): string {
	return text
		.replace(/WT_(OWNED|NULLABLE|NOESCAPE|LENT)\b|WT_COUNTED_BY\(\w+\)/g, "")
		.replace(/\s+/g, " ")
		.replace(/\* /g, "*")
		.replace(/ ([,)])/g, "$1")
		.replace(/\( /g, "(")
		.trim();
}

export function parse(header: string): Abi {
	const text = header.replace(/\/\*[\s\S]*?\*\//g, "");
	const abi: Abi = {
		functions: new Map(),
		constants: new Map(),
		types: new Map(),
		structs: new Map(),
		sized: new Set(),
	};
	for (const [, name = "", value = ""] of text.matchAll(
		/^#define (WT_\w+) (\S.*)$/gm,
	))
		if (/^[\dU(]/.test(value)) abi.constants.set(name, value);
	for (const [, name = "", body = ""] of text.matchAll(
		/^typedef struct (\w+) \{\n([\s\S]*?)^\} \1;$/gm,
	)) {
		const fields = body.split(";").map(plain).filter(Boolean);
		abi.structs.set(name, fields);
		if (fields[0] === "uint32_t struct_size") abi.sized.add(name);
	}
	for (const [line, name = ""] of text.matchAll(
		/^typedef (?!struct \w+ \{).*?(\w+)(?:\)\(.*)?;$/gm,
	))
		abi.types.set(name, plain(line));
	for (const [line, name = ""] of text.matchAll(
		/^WT_API [^(;]*?(\w+)\([\s\S]*?\);$/gm,
	)) {
		abi.functions.set(name, plain(line));
		// A result struct that comes with the caller's idea of its size.
		const pairs = plain(line).matchAll(/(wt_\w+) \*\w+, size_t \w*size\b/g);
		for (const [, struct = ""] of pairs) abi.sized.add(struct);
	}
	return abi;
}

export function breaks(before: Abi, after: Abi): string[] {
	const found: string[] = [];
	const kinds = ["functions", "constants", "types"] as const;
	for (const kind of kinds)
		for (const [name, was] of before[kind]) {
			const now = after[kind].get(name);
			if (now === undefined) found.push(`${name} is gone`);
			else if (now !== was) found.push(`${name} was ${was}, is ${now}`);
		}
	for (const [name, was] of before.structs) {
		const now = after.structs.get(name);
		if (!now) {
			found.push(`${name} is gone`);
			continue;
		}
		const at = was.findIndex((field, i) => field !== now[i]);
		if (at !== -1)
			found.push(`${name}: "${was[at]}" is now "${now[at] ?? "gone"}"`);
		else if (now.length > was.length && !before.sized.has(name))
			found.push(`${name} grew, and callers do not say its size`);
	}
	return found;
}

if (import.meta.main) {
	const crate = resolve(import.meta.dir, "../crates/ffi");
	const current = readFileSync(join(crate, "include/webtransport.h"), "utf8");
	const path = join(crate, "abi/webtransport.h");
	const now = parse(current);
	if (existsSync(path)) {
		const found = breaks(parse(readFileSync(path, "utf8")), now);
		for (const one of found) console.error(one);
		if (found.length > 0) process.exit(1);
		console.log(`C ABI kept: ${now.functions.size} functions`);
	} else {
		console.log("the C ABI is not frozen yet");
		if (process.argv.includes("--frozen")) process.exit(1);
	}
	if (process.argv.includes("--freeze")) {
		mkdirSync(dirname(path), { recursive: true });
		writeFileSync(path, current);
	}
}
