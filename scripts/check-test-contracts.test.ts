import { expect, test } from "bun:test";
import {
	checkRegister,
	checkRejections,
	checkReverse,
	sites,
	verify,
} from "./check-test-contracts.js";

test("all tracked suites have contract references", () => {
	const { requirements, bySuite, suites } = verify();
	expect(requirements.size).toBeGreaterThan(0);
	expect(bySuite.size).toBe(suites.size);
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
		"rs/native/client_stream/send_admission",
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
