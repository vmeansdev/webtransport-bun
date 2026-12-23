import { afterAll, expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	commandRecord,
	nativeGates,
	playwrightReport,
} from "../packages/webtransport/test/helpers/release-evidence-setup.ts";
import { verifyEvidenceFile } from "../tools/interop/verify-evidence.ts";
import { checkReleaseTargets } from "./packaging/package-artifact/checksums.ts";
import { npmCacheDir } from "./packaging/package-artifact/config.ts";
import { sharedEnv } from "./packaging/package-artifact/process-env.ts";
import {
	smokeRuntime,
	verifyRuntime,
	verifySmoke,
} from "./packaging/package-artifact/smoke.ts";
import { headCommit } from "./record-identity.ts";
import { browserExecutionProblems } from "./release-evidence/claims/command-proofs.ts";
import type { ClaimRegistry } from "./release-evidence/claims/types.ts";
import { validateClaimProof } from "./release-evidence/claims/validate.ts";

const commit = "a".repeat(40);
const root = join(import.meta.dir, "..");
const registry = JSON.parse(
	readFileSync(join(root, "docs/release-claims.json"), "utf8"),
) as ClaimRegistry;
function proof(
	id: string,
	files: Record<string, unknown>,
	tag: string | null = null,
) {
	const claim = registry.claims.find((item) => item.id === id);
	if (!claim) throw new Error("Missing registered claim");
	const members = Object.entries(files).map(([name, value]) => ({
		name,
		data: new TextEncoder().encode(JSON.stringify(value)),
	}));
	return validateClaimProof(claim, {
		members,
		commit,
		tag,
		root,
		producerKind: "github-actions",
	}).join("\n");
}
function lane(name: string, os: string, command: string[]) {
	const doc = commandRecord(commit, name, command);
	doc.platform.os = os;
	doc.platform.arch = os === "darwin" ? "arm64" : "x64";
	return doc;
}
function commands(
	id: string,
	records: ReturnType<typeof lane>[],
	tag: string | null = null,
) {
	const files = Object.fromEntries(
		records.map((doc) => [`commands/${doc.name}.json`, doc]),
	);
	return proof(id, files, tag);
}
const systems = { macOS: "darwin", Windows: "win32", Linux: "linux" };

test("R5E1 consumer proof binds all nine platform and runtime lanes", () => {
	const records = Object.entries(systems).flatMap(([label, os]) =>
		["18.20.4", "20.19.0", "22.23.1"].map((version) =>
			lane(
				`package-consumers-${label}-node${version}`,
				os,
				"bun scripts/test-package-artifact.ts build --verify-reproducible --runtime bun --runtime node --runtime deno".split(
					" ",
				),
			),
		),
	);
	const check = () => commands("runtime-consumers", records);
	expect(check()).toBe("");
	expect(
		commands("runtime-consumers", records.slice(1)),
		"consumer cannot omit a Node version",
	).toContain("missing exact command lane package-consumers-macOS-node18.20.4");
	const first = records[0];
	if (!first) throw new Error("empty matrix");
	first.platform.os = "linux";
	expect(check(), "consumer cannot substitute OS").toContain(
		"missing exact command lane",
	);
	first.platform.os = "darwin";
	first.command.pop();
	expect(check()).toContain("missing exact command lane");
});

test("R5E2 platform proof requires cargo and package commands per system", () => {
	const records = Object.entries(systems).flatMap(([label, os]) => [
		lane(`cargo-test-${label}`, os, ["cargo", "test", "--workspace"]),
		lane(`bun-test-${label}`, os, [
			"bun",
			"scripts/test-parallel.ts",
			"packages",
			"--ignore",
			"**/test/wasm/**",
		]),
	]);
	records.push(
		lane("darwin-live-descriptors", "darwin", [
			"bun",
			"scripts/darwin-tooling-gate.ts",
		]),
	);
	expect(commands("cross-platform-matrix", records)).toBe("");
	expect(
		commands(
			"cross-platform-matrix",
			records.filter((r) => r.name !== "darwin-live-descriptors"),
		),
		"Darwin tooling evidence is mandatory",
	).toContain("missing exact command lane darwin-live-descriptors");
	expect(
		commands(
			"cross-platform-matrix",
			records.filter((x) => x.command[0] === "cargo"),
		),
		"cargo alone cannot certify packages",
	).toContain("missing exact command lane bun-test-Windows");
});

test("R5E3 WASM requires executable suite arguments", () => {
	const wasm = "packages/webtransport/test/wasm/";
	for (const [id, name, ...argv] of [
		["wasm-local-gates", "test-wasm", "bun", "run", "test:wasm"],
		[
			"wasm-dynamic-qpack",
			"wasm-qpack",
			"bun",
			"test",
			`${wasm}limits/wasm-qpack-options.test.ts`,
		],
		[
			"wasm-multi-session",
			"wasm-multi-session",
			"bun",
			"test",
			`${wasm}client/wasm-multi-session.test.ts`,
		],
		[
			"wasm-0rtt",
			"wasm-0rtt",
			"bun",
			"test",
			`${wasm}client/wasm-0rtt.test.ts`,
		],
		[
			"wasm-facade-parity",
			"wasm-facade",
			"bun",
			"test",
			`${wasm}facade/wasm-facade.test.ts`,
			`${wasm}facade/wasm-facade-options.test.ts`,
		],
	] as const) {
		const check = (args: string[]) => commands(id, [lane(name, "linux", args)]);
		expect(check(argv)).toBe("");
		expect(check(["echo", ...argv]), "echo cannot certify WASM").toContain(
			"missing exact command lane",
		);
		expect(check(argv.slice(0, -1))).toContain("missing exact command lane");
	}
});

test("the C interface needs both of its lanes, with the sanitizers on", () => {
	const program = ["bun", "scripts/test-c-api.ts"];
	const model = ["cargo", "test", "--locked", "-p", "webtransport-ffi"];
	model.push("--lib", "--features", "model", "model_tests");
	const memory = [...program, "--sanitize=address,undefined"];
	const thread = [...program, "--sanitize=thread"];
	for (const [id, first, second] of [
		["c-api", ["c-api-memory", memory], ["c-api-queue-model", model]],
		[
			"c-api-threads",
			["c-api-threads", thread],
			["c-api-interop", [...program, "--interop"]],
		],
	] as const) {
		const one = lane(first[0], "linux", [...first[1]]);
		const two = lane(second[0], "linux", [...second[1]]);
		expect(commands(id, [one, two])).toBe("");
		expect(commands(id, [one])).toContain("missing exact command lane");
		const plain = lane(first[0], "linux", program);
		expect(commands(id, [plain, two])).toContain("missing exact command lane");
	}
});

test("R5E4 candidate tag controls the audited version", () => {
	const install = lane("npm-install-published", "linux", [
		"npm",
		"install",
		"--ignore-scripts",
		"--save-exact",
		"@webtransport-bun/webtransport@1.0.0-rc.3",
	]);
	const audit = lane("npm-audit-signatures", "linux", [
		"npm",
		"audit",
		"signatures",
	]);
	const check = (tag: string | null) =>
		commands("supply-chain-provenance", [install, audit], tag);
	expect(check("v1.0.0-rc.3")).toBe("");
	expect(check(null)).toContain("bound candidate tag");
	expect(
		check("v1.0.0-rc.4"),
		"wrong npm version cannot certify candidate",
	).toContain("missing exact command lane npm-install-published");
	audit.command.unshift("echo");
	expect(check("v1.0.0-rc.3")).toContain(
		"missing exact command lane npm-audit-signatures",
	);
});

test("R5E5 command identity rejects stale Actions SHA", () => {
	const dir = mkdtempSync(join(tmpdir(), "record-id-"));
	try {
		execFileSync("git", ["init", "--quiet", dir], { timeout: 5000 });
		writeFileSync(join(dir, ".git", "HEAD"), `${commit}\n`);
		expect(headCommit(dir, commit)).toBe(commit);
		expect(
			() => headCommit(dir, "b".repeat(40)),
			"declared SHA cannot replace checkout",
		).toThrow("GITHUB_SHA disagrees");
		expect(() => headCommit(dir, "not-a-revision")).toThrow(
			"GITHUB_SHA disagrees",
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("R5E6 command summaries cover exact record identities", () => {
	const files = nativeGates(commit);
	const check = () => proof("native-local-gates", files);
	expect(check()).toBe("");
	const entries = files["summary.json"].records;
	const [original, other] = entries;
	if (!original || !other) throw new Error("missing summary rows");
	for (const change of [
		{ artifactSha256: "f".repeat(64) },
		{ path: "commands/missing.json" },
		{ name: "renamed" },
		other,
	]) {
		entries[0] = { ...original, ...change };
		expect(check(), "summary must match each record").toContain(
			"summary does not match command identities",
		);
		entries[0] = original;
	}
});

test("R5E7 browser identity rejects partial and contradictory results", () => {
	const native = playwrightReport();
	const check = () =>
		proof("chromium-native-interop", { "interop-evidence.json": native });
	expect(check(), "independent native execution inventory").toBe("");
	const wasm = (report: unknown) =>
		proof("chromium-wasm-interop", { "interop-evidence-wasm.json": report });
	expect(
		wasm(playwrightReport("chromium-wasm-interop")),
		"independent WASM execution inventory",
	).toBe("");
	expect(wasm(native)).toContain("incorrect browser or server configuration");
	const specs = native.suites[0]?.suites[0]?.specs;
	const first = specs?.[0]?.tests[0];
	const result = first?.results[0];
	if (!specs || !first || !result) throw new Error("empty browser fixture");
	Object.assign(result, { error: { message: "contradiction" } });
	expect(check(), "browser error contradicts pass").toContain(
		"contradictory browser result",
	);
	Reflect.deleteProperty(result, "error");
	first.projectId = "firefox";
	expect(check(), "browser execution must match project").toContain(
		"unexpected browser case or project",
	);
	first.projectId = "chromium-webtransport";
	specs.pop();
	native.stats.expected--;
	expect(
		check(),
		"matching totals cannot certify partial browser suite",
	).toContain("incomplete browser suite");
});

test("R5P1 release binaries have exact ABI and membership", () => {
	const binaries = [
		"darwin-arm64",
		"darwin-x64",
		"linux-x64-gnu",
		"win32-x64-msvc",
	].map((target) => `webtransport-native.${target}.node`);
	expect(() => checkReleaseTargets(binaries)).not.toThrow();
	for (const target of ["linux-x64-musl", "linux-x64", "win32-x64"]) {
		const wrong = [...binaries];
		wrong[target.startsWith("linux") ? 2 : 3] =
			`webtransport-native.${target}.node`;
		expect(
			() => checkReleaseTargets(wrong),
			"wrong release ABI refused",
		).toThrow("release prebuild set");
	}
	expect(
		() => checkReleaseTargets([...binaries, "extra.node"]),
		"unexpected release binary refused",
	).toThrow("release prebuild set");
});

test("R5P3 package environment excludes external addon", () => {
	const key = "WEBTRANSPORT_NATIVE_ADDON_PATH";
	const previous = process.env[key];
	try {
		process.env[key] = "/fixture/external.node";
		expect(
			sharedEnv()[key],
			"installed package cannot inherit addon override",
		).toBeUndefined();
		expect(process.env[key]).toBe("/fixture/external.node");
	} finally {
		if (previous === undefined) delete process.env[key];
		else process.env[key] = previous;
	}
});

test("R5P4 smoke requires runtime identity and a single terminal marker", () => {
	const marker = "node exact-package import + datagram + uni + bidi smoke OK";
	expect(() => verifySmoke("node", `${marker}\r\n`)).not.toThrow();
	for (const value of [
		"",
		`${marker}\n${marker}`,
		`${marker}\nlate output`,
		marker.replace("node", "deno"),
	])
		expect(
			() => verifySmoke("node", value),
			"empty or ambiguous smoke refused",
		).toThrow("smoke completion");
	expect(() => verifyRuntime("node", "v20.19.0", "20.19.0")).not.toThrow();
	expect(() =>
		verifyRuntime(
			"deno",
			"deno 2.9.3 (stable, release, x86_64-unknown-linux-gnu)\nv8 14.0",
			"20.19.0",
		),
	).not.toThrow();
	expect(() => verifyRuntime("bun", "1.5.0", "20.19.0")).not.toThrow();
	expect(
		() => verifyRuntime("node", "v18.20.4", "20.19.0"),
		"runtime version must match CI lane",
	).toThrow("unexpected node version");
	expect(() => verifyRuntime("bun", "")).toThrow("unexpected bun version");
	expect(() => smokeRuntime("other")).toThrow("unsupported smoke runtime");
});

afterAll(() => rmSync(npmCacheDir, { recursive: true, force: true }));
test("browser proof requires worker execution and runtime skip evidence", () => {
	const report = playwrightReport();
	const check = () =>
		proof("chromium-native-interop", { "interop-evidence.json": report });
	const specs = report.suites[0]?.suites[0]?.specs;
	const first = specs?.[0]?.tests[0];
	const result = first?.results[0];
	if (!specs || !first || !result) throw Error("missing execution fixture");
	for (const field of ["workerIndex", "parallelIndex", "duration"] as const) {
		const saved = result[field];
		result[field] = -1;
		expect(check(), `invalid ${field}`).toContain(
			"invalid Playwright worker or duration",
		);
		result[field] = saved;
	}
	for (const source of [first, result]) {
		Object.assign(source, { annotations: [{ type: "skip" }] });
		expect(
			check(),
			source === first
				? "case skip contradicts pass"
				: "attempt skip contradicts pass",
		).toContain("required Playwright case did not pass");
		source.annotations = [];
	}
	const optional = specs.find(
		(spec) => spec.title === "getStats returns connection stats when available",
	)?.tests[0];
	const attempt = optional?.results[0];
	if (!optional || !attempt) throw Error("missing getStats fixture");
	const reason = {
		type: "skip",
		description: "Browser does not implement WebTransport.getStats",
	};
	Object.assign(optional, {
		status: "skipped",
		expectedStatus: "skipped",
		annotations: [reason],
	});
	Object.assign(attempt, { status: "skipped", annotations: [reason] });
	report.stats.expected--;
	report.stats.skipped++;
	expect(check(), "feature probe may skip").toBe("");
	attempt.annotations = [];
	expect(check(), "attempt must explain skip").toContain(
		"required Playwright case did not pass",
	);
	Object.assign(attempt, { annotations: [reason] });
	optional.annotations = [];
	expect(check(), "case must explain skip").toContain(
		"required Playwright case did not pass",
	);
	Object.assign(optional, {
		annotations: [{ ...reason, description: "disabled" }],
	});
	expect(check(), "only unavailable API may skip").toContain(
		"required Playwright case did not pass",
	);
	Object.assign(optional, { annotations: [{ ...reason, type: "fixme" }] });
	expect(check(), "fixme cannot qualify").toContain(
		"required Playwright case did not pass",
	);
});

test("browser producer compares actual executions with discovered identities", () => {
	const dir = mkdtempSync(join(tmpdir(), "browser-run-"));
	try {
		const path = join(dir, "interop-evidence-wasm.json");
		const run = playwrightReport("chromium-wasm-interop");
		const discovered = structuredClone(run);
		const specs = discovered.suites[0]?.suites[0]?.specs;
		if (!specs?.[0]) throw Error("missing discovery fixture");
		for (const spec of specs)
			for (const entry of spec.tests) entry.results = [];
		const check = (doc: unknown) => {
			writeFileSync(path, JSON.stringify(doc));
			verifyEvidenceFile(path, "interop", () => discovered);
		};
		expect(() => check(run), "all WASM executions").not.toThrow();
		expect(
			() => check({ config: run.config }),
			"discovery alone is not execution",
		).toThrow("missing Playwright execution report");
		expect(() => check(discovered), "list cannot replace run").toThrow(
			"missing or retried Playwright execution",
		);
		const first = specs[0];
		const id = first.id;
		first.id = `${"a".repeat(20)}-${"b".repeat(20)}`;
		expect(() => check(run), "different test id").toThrow(
			"execution does not match discovered",
		);
		first.id = id;
		first.line++;
		expect(() => check(run), "different test location").toThrow(
			"execution does not match discovered",
		);
		first.line--;
		first.column++;
		expect(() => check(run), "different test column").toThrow(
			"execution does not match discovered",
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("fault report uses its independently discovered case", () => {
	const doc = playwrightReport("fault-matrix");
	expect(
		browserExecutionProblems("fault-matrix", [
			{ name: "fault-matrix-report.json", doc },
		]),
		"independent fault execution inventory",
	).toEqual([]);
});
