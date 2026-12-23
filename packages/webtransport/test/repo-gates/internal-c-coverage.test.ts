import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import ts from "typescript";
import { type Abi, parse } from "../../../../scripts/check-c-abi.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const read = (path: string) => readFileSync(join(ROOT, path), "utf8");
const SOURCE = "packages/webtransport/src";

/** The option types, and what a server and a session can do. */
const TYPES: Record<string, string[]> = {
	"native/types/types-server-options.ts": ["ServerOptions"],
	"native/types/types-server.ts": ["WebTransportServer"],
	"native/types/types-limits.ts": ["LimitsOptions", "EgressPacerOptions"],
	"native/types/types-client-options.ts": ["ClientOptions"],
	"native/types/types-session.ts": ["ServerSession", "StreamOpenOptions"],
	"native/types/types-tls.ts": [
		"ServerTlsOptions",
		"ServerTlsSniEntry",
		"ServerTlsUpdate",
	],
	"native/options/quic-lb.ts": ["QuicLbOptions"],
	"shared/types.ts": ["RateLimitOptions"],
};

/** Exports of the package that are not about talking to a peer. */
const NOT_NATIVE = new Set([
	"nativeToWebTransportLike",
	"toWebTransport",
	"decodeQuicLbConfigRotation",
	"decodeQuicLbServerId",
	"quicLbCidLength",
]);

/** `Type.member`, and `Type.member.inner` for types written in place. */
function members(path: string, wanted: string[]): string[] {
	const file = ts.createSourceFile(
		path,
		read(join(SOURCE, path)),
		ts.ScriptTarget.Latest,
		true,
	);
	const found: string[] = [];
	const visit = (node: ts.Node, prefix: string): void => {
		if (ts.isFunctionTypeNode(node)) return;
		const named = ts.isPropertySignature(node) || ts.isMethodSignature(node);
		if (!named) {
			ts.forEachChild(node, (child) => visit(child, prefix));
			return;
		}
		const name = `${prefix}.${node.name.getText()}`;
		found.push(name);
		if (ts.isPropertySignature(node) && node.type) visit(node.type, name);
	};
	for (const statement of file.statements) {
		const type =
			ts.isTypeAliasDeclaration(statement) ||
			ts.isInterfaceDeclaration(statement);
		if (type && wanted.includes(statement.name.text))
			ts.forEachChild(statement, (child) => visit(child, statement.name.text));
	}
	return found;
}

/** Functions the package exports, written `lowerCase`. */
function functions(): string[] {
	const text = read(join(SOURCE, "index.ts")).split("@internal")[0] ?? "";
	const lists = [...text.matchAll(/^export \{([^}]*)\}/gm)];
	const listed = lists.flatMap(([, names = ""]) => names.split(","));
	const own = [...text.matchAll(/^export (?:async )?function (\w+)/gm)];
	return [...listed, ...own.map(([, name = ""]) => name)]
		.map((name) => name.trim())
		.filter((name) => /^[a-z]/.test(name) && !NOT_NATIVE.has(name));
}

function rows(): Map<string, string> {
	const table =
		read("docs/C_API.md").split("## What the Bun package has")[1] ?? "";
	const lines = [...table.matchAll(/^\| `([\w.]+)` \| (.+) \|$/gm)];
	const all = new Map(lines.map(([, name = "", c = ""]) => [name, c]));
	expect(all.size).toBe(lines.length);
	return all;
}

function known(abi: Abi, name: string): boolean {
	const [owner = "", field] = name.split(".");
	if (field)
		return !!abi.structs
			.get(owner)
			?.some((one) => one.split(/[ *]/).at(-1) === field);
	return abi.functions.has(name) || abi.constants.has(name);
}

describe("docs/C_API.md", () => {
	const wanted = [
		...Object.entries(TYPES).flatMap(([path, names]) => members(path, names)),
		...functions(),
	];

	test("reads every type it is asked to", () => {
		for (const name of Object.values(TYPES).flat())
			expect(wanted.some((member) => member.startsWith(`${name}.`))).toBe(true);
		expect(wanted).toContain("ClientOptions.tls.caPem");
		expect(wanted).toContain("connect");
	});

	test("says where each option of the package is in C", () => {
		const listed = rows();
		// `address: { host, port }` is one thing.
		const missing = wanted.filter(
			(name) =>
				!listed.has(name) && !name.startsWith("WebTransportServer.address."),
		);
		expect(missing).toEqual([]);
		const gone = [...listed.keys()].filter((name) => !wanted.includes(name));
		expect(gone).toEqual([]);
	});

	test("names C that exists, or says why there is none", () => {
		const headers = ["webtransport", "webtransport_experimental"].map((name) =>
			parse(read(`crates/ffi/include/${name}.h`)),
		);
		for (const [name, c] of rows()) {
			const [first] = /wt_[\w.]+|WT_\w+/.exec(c) ?? [];
			if (first === undefined) expect(c, name).toMatch(/^— \w/);
			else
				expect(
					headers.some((abi) => known(abi, first)),
					name,
				).toBe(true);
		}
	});
});
