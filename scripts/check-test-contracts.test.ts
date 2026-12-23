import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
	checkRegister,
	checkRejections,
	checkReverse,
	sites,
	suiteAlias,
	verify,
} from "./check-test-contracts.js";
import {
	executionManifest,
	generatedEntrypoints,
	targets,
} from "./test-execution.ts";

test("all tracked suites have contract references", () => {
	const { requirements, bySuite, suites } = verify();
	expect(requirements.size).toBeGreaterThan(0);
	expect(bySuite.size).toBe(suites.size);
	expect([...bySuite.keys()].sort()).toEqual([...suites.keys()].sort());
});
const paths = new Set(["docs/SPEC.md"]);
const suites = new Map([["one", "one.test.ts"]]);
const row = "| CLOSE | SPEC.md | Close once | one |";
for (const [label, doc, reason] of [
	["unmapped", "", /Unmapped suite/],
	["phantom", row.replace("one |", "two |"), /Unknown suite/],
	["duplicate", `${row}\n${row}`, /Duplicate ID/],
	["dangling", row.replace("SPEC", "UNKNOWN"), /Missing source/],
	["empty", row.replace("Close once", ""), /Malformed/],
	["repeated", row.replace("one |", "one one |"), /Duplicate membership/],
] as const)
	test(`rejects ${label} contract`, () => {
		expect(() => checkRegister(doc, suites, paths)).toThrow(reason);
	});
test("reverse lookup rejects unknown requirement IDs", () => {
	expect(() =>
		checkReverse(new Map(), new Map([["one", ["UNKNOWN"]]])),
	).toThrow(/Unknown requirement/);
});

test("count registrations once at the outer call", () => {
	const source = [
		'test.serial.skipIf(off)("serial",()=>expect(1).toBe(1))',
		'test.skipIf(off)("conditional", fn)',
		'test.each(values)("row", fn)',
		"test.beforeEach(fn)",
		"test.setTimeout(500)",
		'describeCloseWaitsForFinAck("native")',
		"expectTypeOf(value).toEqualTypeOf<number>()",
	].join("\n");
	expect(
		sites("sample.ts", source).map(({ line, kind }) => [line, kind]),
	).toEqual([
		[1, "case"],
		[1, "assertion"],
		[2, "case"],
		[3, "case"],
		[6, "generator"],
		[7, "assertion"],
	]);
	expect(
		sites(
			"sample.rs",
			'#[tokio::test(flavor = "multi_thread")]\nasync fn works() {assert!(true);}',
		).map((s) => s.kind),
	).toEqual(["case", "assertion"]);
});

test("test-only Rust assertion helpers are indexed without a test attribute", () => {
	const { suites } = verify();
	for (const alias of [
		"rs/wasm/endpoint_tests/helpers",
		"rs/wasm/endpoint_tests/session_lifecycle",
		"rs/core/client_stream/send_admission",
	]) {
		const path = suites.get(alias);
		if (!path) throw Error(`Missing helper ${alias}`);
		expect(sites(path).some((site) => site.kind === "assertion")).toBe(true);
	}
});

test("rejection checks distinguish watchdogs from the intended failure", () => {
	for (const matcher of [
		"toBeDefined()",
		"toBeTruthy()",
		"toThrow()",
		"toThrow(Error)",
		"toThrow(/.*/)",
		"toBeInstanceOf(Error)",
	]) {
		expect(() =>
			checkRejections(
				"example.ts",
				`await expect(withTimeout(write(),1000,"write")).rejects.
${matcher}`,
			),
		).toThrow(/example.ts:1: broad rejection/);
	}
	for (const source of [
		"expect(p).rejects.toBe(failure)",
		"expect(p).rejects.toThrow(/refused/)",
		"expect(p).rejects.toBeInstanceOf(TypeError)",
		'"expect(p).rejects.toBeDefined()"',
		"// expect(p).rejects.toThrow()",
	]) {
		expect(() => checkRejections("example.ts", source)).not.toThrow();
	}
});

test("A01 defaults gate has a substantive tracked requirement", () => {
	const path = "scripts/check-defaults.test.py";
	expect(suiteAlias(path)).toBe(path);
	const doc = readFileSync(
		resolve(import.meta.dir, "../docs/TEST_CONTRACTS.md"),
		"utf8",
	);
	const register = doc
		.split("\n")
		.filter((line) => line.startsWith("| DEFAULTS-REGISTRY |"))
		.join("\n");
	const sample = new Map([[path, path]]);
	const docs = new Set(["docs/defaults/README.md"]);
	const { requirements, bySuite } = checkRegister(register, sample, docs);
	expect(requirements.get("DEFAULTS-REGISTRY")?.rule).toMatch(
		/source drift.*unregistered.*stale calibration evidence/,
	);
	expect(bySuite.get(path)).toEqual(["DEFAULTS-REGISTRY"]);
	expect(() => checkRegister("", sample, docs)).toThrow(
		"Unmapped suite scripts/check-defaults.test.py",
	);
	expect(() => checkReverse(requirements, new Map())).toThrow(
		"Missing reverse membership scripts/check-defaults.test.py",
	);
});

test("A10 example command is a blocking job step", () => {
	const path = "examples/stream-limit.test.ts";
	const alias = "examples/stream-limit";
	const sample = new Map([[alias, path]]);
	const rules = targets.filter((t) => t.match.test(path));
	const plans = executionManifest(sample, rules);
	expect(plans.get(alias)).toEqual([
		{
			workflow: "test",
			job: "test",
			condition: "runner.os == 'Linux'",
			command: "bun test examples/stream-limit.test.ts",
		},
	]);
	expect(() => executionManifest(new Map(), rules)).toThrow(
		"Stale execution target",
	);
	expect(() => executionManifest(sample, [])).toThrow(
		"No execution target for examples/stream-limit",
	);
	for (const patch of [
		{ run: "# bun test examples/stream-limit.test.ts" },
		{ run: "echo bun test examples/stream-limit.test.ts" },
		{ if: false },
		{ "continue-on-error": true },
		{ run: "bun test examples/stream-limit.test.ts || true" },
		{ run: "exit 0\nbun test examples/stream-limit.test.ts" },
		{ run: "if false; then\nbun test examples/stream-limit.test.ts\nfi" },
		{ run: "cat <<EOF\nbun test examples/stream-limit.test.ts\nEOF" },
		{ shell: "echo {0}" },
	]) {
		const step = {
			if: "runner.os == 'Linux'",
			run: "bun test examples/stream-limit.test.ts",
			...patch,
		};
		expect(() =>
			executionManifest(sample, rules, () =>
				JSON.stringify({ jobs: { test: { steps: [step] } } }),
			),
		).toThrow(
			"Missing blocking execution in test/test: bun test examples/stream-limit.test.ts",
		);
	}
});

test("A10 standalone, generated, browser and fork suites resolve to CI commands", () => {
	const sample = new Map<string, string>();
	for (const path of [
		"scripts/install-wasm-ubuntu.test.sh",
		"scripts/verify-firefox-ubuntu.test.sh",
		"scripts/test-codeql-transfer.sh",
		"scripts/verify-stream-progress.mjs",
		"vendor/quinn-proto-fork/src/tests/mod.rs",
		"vendor/wtransport-fork/wtransport-proto/src/frame/cancellation_tests.rs",
		"vendor/wtransport-fork/wtransport/tests/session_close.rs",
		"packages/webtransport/test/helpers/fin-ack-suite.ts",
		"tools/interop/tests-qpack/qpack.pw.ts",
	]) {
		const alias = suiteAlias(path);
		if (!alias) throw Error(`Missing suite ${path}`);
		sample.set(alias, path);
	}
	const rules = targets.filter((rule) =>
		Array.from(sample.values()).some((p) => rule.match.test(p)),
	);
	const plans = executionManifest(sample, rules);
	expect(
		plans.get("scripts/verify-stream-progress.mjs")?.map((row) => row.command),
	).toEqual(["node scripts/verify-stream-progress.mjs"]);
	expect(plans.get("helpers/fin-ack-suite.ts")?.map((row) => row.job)).toEqual([
		"test",
		"wasm",
	]);
	expect(plans.size).toBe(9);
});

test("vendored fork and native cargo plans bind macOS and Windows execution to their Rust jobs", () => {
	const forkPath = "vendor/wtransport-fork/wtransport/tests/session_close.rs";
	const nativePath = "crates/reference/src/load_client/deadline_tests.rs";
	const forkAlias = suiteAlias(forkPath);
	const nativeAlias = suiteAlias(nativePath);
	if (!forkAlias || !nativeAlias) {
		throw new Error("Missing suite alias for vendored or native path");
	}
	const sample = new Map<string, string>([
		[forkAlias, forkPath],
		[nativeAlias, nativePath],
	]);
	const rules = targets.filter((rule) =>
		[forkPath, nativePath].some((path) => rule.match.test(path)),
	);
	const plans = executionManifest(sample, rules);
	expect(plans.get(forkAlias)?.map((row) => row.job)).toEqual([
		"macos-rust-checks",
		"windows-forks",
		"linux-rust-checks",
	]);
	expect(plans.get(nativeAlias)?.map((row) => row.job)).toEqual([
		"test",
		"macos-rust-checks",
		"windows-rust-checks",
	]);
	const without = (job: string) => () => {
		const document = Bun.YAML.parse(
			readFileSync(
				resolve(import.meta.dir, "../.github/workflows/test.yml"),
				"utf8",
			),
		) as { jobs: Record<string, unknown> };
		delete document.jobs[job];
		return JSON.stringify(document);
	};
	for (const job of ["macos-rust-checks", "windows-rust-checks"])
		expect(() => executionManifest(sample, rules, without(job))).toThrow(
			`Missing blocking execution in test/${job}:`,
		);
});

test("generator registration must survive for both server engines", () => {
	const helper = "helpers/fin-ack-suite.ts";
	const suites = new Map([[helper, `packages/webtransport/test/${helper}`]]);
	for (const engine of ["native", "wasm"]) {
		const alias = `cross-engine/close-waits-for-fin-ack-${engine}-server`;
		suites.set(alias, `packages/webtransport/test/${alias}.test.ts`);
	}
	expect(generatedEntrypoints(suites).get(helper)).toHaveLength(2);
	expect(() =>
		generatedEntrypoints(suites, (path) => {
			const source = readFileSync(resolve(import.meta.dir, "..", path), "utf8");
			return source.replace(
				'describeCloseWaitsForFinAck("wasm")',
				'// describeCloseWaitsForFinAck("wasm")',
			);
		}),
	).toThrow("Missing wasm generator for helpers/fin-ack-suite.ts");
});

test("blocked writer registrations retain both server filters", () => {
	const helper = "helpers/blocked-write-cases.ts";
	const suites = new Map([[helper, `packages/webtransport/test/${helper}`]]);
	for (const engine of ["native", "wasm"]) {
		const alias = `cross-engine/blocked-write-session-end-${engine}-server`;
		suites.set(alias, `packages/webtransport/test/${alias}.test.ts`);
	}
	expect(generatedEntrypoints(suites).get(helper)).toHaveLength(2);
	expect(() =>
		generatedEntrypoints(suites, (path) =>
			readFileSync(resolve(import.meta.dir, "..", path), "utf8").replace(
				'c.server === "native"',
				'c.server === "wasm"',
			),
		),
	).toThrow("Missing native generator for helpers/blocked-write-cases.ts");
});

test("A10 multi-command steps cannot hide an early exit", () => {
	const path = "scripts/install-wasm-ubuntu.test.sh";
	const rules = targets.filter((t) => t.match.test(path));
	const suite = new Map([[path, path]]);
	expect(executionManifest(suite, rules).has(path)).toBe(true);
	expect(() =>
		executionManifest(suite, rules, (file) =>
			readFileSync(resolve(import.meta.dir, "..", file), "utf8").replace(
				"bash scripts/install-wasm-ubuntu.test.sh",
				"exit 0\n          bash scripts/install-wasm-ubuntu.test.sh",
			),
		),
	).toThrow(
		"Missing blocking execution in test/wasm: bash scripts/install-wasm-ubuntu.test.sh",
	);
});

test.each([
	[
		"unused callback",
		"test(caseName(c), () => runCase(c), 30_000);",
		"void (() => runCase(c));",
	],
	["empty selector", 'c.server === "native"', 'false && c.server === "native"'],
	["disabled registration", "test(caseName(c)", "test.skip(caseName(c)"],
	[
		"unrelated selector",
		'cases.filter((c) => c.server === "native")',
		"cases.filter(() => false)",
	],
	[
		"uninvoked FIN helper",
		'describeCloseWaitsForFinAck("native");',
		'void (() => describeCloseWaitsForFinAck("native"));',
	],
])("generator validation rejects %s", (_, before, after) => {
	const fin = before.includes("FinAck");
	const helper = fin
		? "helpers/fin-ack-suite.ts"
		: "helpers/blocked-write-cases.ts";
	const family = fin ? "close-waits-for-fin-ack" : "blocked-write-session-end";
	const suite = new Map([[helper, `packages/webtransport/test/${helper}`]]);
	for (const server of ["wasm", "native"]) {
		const alias = `cross-engine/${family}-${server}-server`;
		suite.set(alias, `packages/webtransport/test/${alias}.test.ts`);
	}
	expect(() =>
		generatedEntrypoints(suite, (path) => {
			const src = readFileSync(resolve(import.meta.dir, "..", path), "utf8");
			if (!path.endsWith("-native-server.test.ts")) return src;
			if (!src.includes(before)) throw Error("Registration fixture changed");
			return src.replace(before, after);
		}),
	).toThrow(`Missing native generator for ${helper}`);
});
