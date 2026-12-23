import { isDeepStrictEqual } from "node:util";
import { RELEASE_TAG } from "../lib/constants.ts";
import { isObject } from "./proof-helpers.ts";

export type RecordFile = {
	name: string;
	doc: {
		schemaVersion: number;
		kind: string;
		commit: string;
		command: string[];
		exitCode: number;
		name: string;
		artifactSha256: string;
		platform?: { os?: string; runtime?: string };
	};
};

const platforms = { Linux: "linux", macOS: "darwin", Windows: "win32" };
type Lane = { name: string; os: string; command: string[] };
function linux(name: string, ...command: string[]): Lane {
	return { name, os: "linux", command };
}
const wasmRoot = "packages/webtransport/test/wasm/";
const wasm = new Map([
	["wasm-local-gates", linux("test-wasm", "bun", "run", "test:wasm")],
	[
		"wasm-dynamic-qpack",
		linux(
			"wasm-qpack",
			"bun",
			"test",
			`${wasmRoot}limits/wasm-qpack-options.test.ts`,
		),
	],
	[
		"wasm-multi-session",
		linux(
			"wasm-multi-session",
			"bun",
			"test",
			`${wasmRoot}client/wasm-multi-session.test.ts`,
		),
	],
	[
		"wasm-0rtt",
		linux("wasm-0rtt", "bun", "test", `${wasmRoot}client/wasm-0rtt.test.ts`),
	],
	[
		"wasm-facade-parity",
		linux(
			"wasm-facade",
			"bun",
			"test",
			`${wasmRoot}facade/wasm-facade.test.ts`,
			`${wasmRoot}facade/wasm-facade-options.test.ts`,
		),
	],
]);
const cApi = new Map([
	[
		"c-api",
		[
			linux(
				"c-api-memory",
				"bun",
				"scripts/test-c-api.ts",
				"--sanitize=address,undefined",
			),
			linux(
				"c-api-queue-model",
				...["cargo", "test", "--locked", "-p", "webtransport-ffi", "--lib"],
				...["--features", "model", "model_tests"],
			),
		],
	],
	[
		"c-api-threads",
		[
			linux(
				"c-api-threads",
				"bun",
				"scripts/test-c-api.ts",
				"--sanitize=thread",
			),
			linux("c-api-interop", "bun", "scripts/test-c-api.ts", "--interop"),
		],
	],
]);

export function checkMatrix(
	id: string,
	records: RecordFile[],
	tag?: string | null,
): string[] {
	const lanes: Lane[] = [];
	const single = wasm.get(id);
	if (single) {
		// A shared artifact contains the other four claims. Only the requested
		// claim is required, but no unrelated commands can stand in for it.
		lanes.push(single);
		for (const lane of wasm.values())
			if (
				lane !== single &&
				records.some((record) => record.doc.name === lane.name)
			)
				lanes.push(lane);
	} else if (cApi.has(id)) {
		lanes.push(...(cApi.get(id) ?? []));
	} else if (id === "runtime-consumers") {
		for (const [label, os] of Object.entries(platforms))
			for (const version of ["18.20.4", "20.19.0", "22.23.1"])
				lanes.push({
					name: `package-consumers-${label}-node${version}`,
					os,
					command: [
						"bun",
						"scripts/test-package-artifact.ts",
						"build",
						"--verify-reproducible",
						"--runtime",
						"bun",
						"--runtime",
						"node",
						"--runtime",
						"deno",
					],
				});
	} else if (id === "cross-platform-matrix" || id === "native-local-gates") {
		// The native claim selects the single ubuntu-24.04 artifact. Both claims
		// also retain registry-declared argv and platform checks in commandRecords.
		const selected =
			id === "native-local-gates" ? { Linux: "linux" } : platforms;
		for (const [label, os] of Object.entries(selected)) {
			lanes.push({
				name: `cargo-test-${label}`,
				os,
				command: ["cargo", "test", "--workspace"],
			});
			lanes.push({
				name: `bun-test-${label}`,
				os,
				command: [
					"bun",
					"scripts/test-parallel.ts",
					"packages",
					"--ignore",
					"**/test/wasm/**",
				],
			});
		}
		if (id === "cross-platform-matrix") {
			lanes.push({
				name: "darwin-live-descriptors",
				os: "darwin",
				command: ["bun", "scripts/darwin-tooling-gate.ts"],
			});
		}
	} else if (id === "supply-chain-provenance") {
		if (!tag || !RELEASE_TAG.test(tag))
			return ["supply-chain proof requires the bound candidate tag"];
		lanes.push(
			linux(
				"npm-install-published",
				"npm",
				"install",
				"--ignore-scripts",
				"--save-exact",
				`@webtransport-bun/webtransport@${tag.slice(1)}`,
			),
			linux("npm-audit-signatures", "npm", "audit", "signatures"),
		);
	} else return [`unknown command proof ${id}`];
	const problems: string[] = [];
	if (records.length !== lanes.length)
		problems.push(`expected exactly ${lanes.length} command lanes`);
	for (const lane of lanes) {
		if (
			!records.some(
				({ doc }) =>
					doc.name === lane.name &&
					doc.platform?.os === lane.os &&
					doc.platform.runtime === "bun" &&
					isDeepStrictEqual(doc.command, lane.command),
			)
		)
			problems.push(`missing exact command lane ${lane.name}`);
	}
	return problems;
}

export function summaryMatches(
	path: string,
	entries: unknown,
	records: RecordFile[],
): boolean {
	if (!Array.isArray(entries) || entries.length !== records.length)
		return false;
	const prefix = path.slice(0, path.lastIndexOf("/") + 1);
	const byPath = new Map(records.map((record) => [record.name, record.doc]));
	const names = new Set<string>();
	for (const entry of entries) {
		if (!isObject(entry) || typeof entry.path !== "string") return false;
		const record = byPath.get(prefix + entry.path);
		if (
			!record ||
			record.name !== entry.name ||
			record.artifactSha256 !== entry.artifactSha256 ||
			names.has(record.name)
		)
			return false;
		names.add(record.name);
		byPath.delete(prefix + entry.path);
	}
	return byPath.size === 0;
}
