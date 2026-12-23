import { expect, test } from "bun:test";
import {
	collectCommand,
	testArgs,
	testName,
	validateResult,
} from "./darwin-tooling-gate";

const good = `(pass) soak campaign integrity > ${testName} [1.00ms]\n 1 pass\n 0 fail\n`;
test("Darwin tooling exact selection", () => {
	expect(testArgs).toEqual([
		"test",
		"tools/load/soak-addon.test.ts",
		"-t",
		testName,
	]);
	expect(() => validateResult(0, good)).not.toThrow();
});
test("Darwin tooling rejects command failure", () => {
	expect(() => validateResult(1, good)).toThrow(
		"Darwin tooling command failed",
	);
});
test("Darwin tooling rejects missing selection", () => {
	expect(() => validateResult(0, " 0 pass\n 0 fail\n")).toThrow(
		"Darwin tooling named result missing",
	);
	expect(() => validateResult(0, good.replace(testName, "other"))).toThrow(
		"Darwin tooling named result missing",
	);
});
test("Darwin tooling rejects skips and extra cases", () => {
	expect(() => validateResult(0, good.replace("(pass)", "(skip)"))).toThrow(
		"Darwin tooling named result missing",
	);
	expect(() => validateResult(0, good + "(todo) other\n")).toThrow(
		"Darwin tooling named result missing",
	);
	expect(() => validateResult(0, good + " 1 skip\n")).toThrow(
		"Darwin tooling counts invalid",
	);
});
test("Darwin tooling rejects malformed counts", () => {
	expect(() => validateResult(0, good.replace("1 pass", "2 pass"))).toThrow(
		"Darwin tooling counts invalid",
	);
	expect(() => validateResult(0, good.replace("0 fail", "1 fail"))).toThrow(
		"Darwin tooling counts invalid",
	);
});
test("Darwin tooling drains both streams", async () => {
	const result = await collectCommand([
		process.execPath,
		"-e",
		'console.log("out"); console.error("err"); process.exit(3)',
	]);
	expect(result).toEqual({ stdout: "out\n", stderr: "err\n", code: 3 });
});
test("Darwin tooling rejects truncated output", async () => {
	let message = "no rejection";
	try {
		await collectCommand([
			process.execPath,
			"-e",
			'process.stdout.write("x".repeat(1048577))',
		]);
	} catch (error) {
		message = String(error);
	}
	expect(message).toContain("Darwin tooling output truncated");
});
test("Darwin tooling bounds inherited pipes", async () => {
	let message = "no rejection";
	try {
		await collectCommand(
			[
				process.execPath,
				"-e",
				'Bun.spawn([process.execPath,"-e","setTimeout(()=>{},500)"],{stdout:"inherit",stderr:"inherit"})',
			],
			50,
		);
	} catch (error) {
		message = String(error);
	}
	expect(message).toContain("Darwin tooling timed out");
});

import { readFileSync } from "node:fs";

const workflow = Bun.YAML.parse(
	readFileSync(".github/workflows/test.yml", "utf8"),
) as {
	jobs: {
		test: {
			steps: {
				name?: string;
				if?: string;
				run?: string;
				"timeout-minutes"?: number;
				"continue-on-error"?: boolean;
			}[];
		};
	};
};
const steps = workflow.jobs.test.steps;
const darwin = steps.find(
	(s) => s.name === "Darwin live descriptor tooling gate",
);
const linux = steps.find(
	(s) => s.name === "Tooling and release gate unit tests",
);
test("Darwin workflow requires macOS", () => {
	if (
		!darwin ||
		darwin.if !== "runner.os == 'macOS'" ||
		darwin["continue-on-error"]
	)
		throw Error("Darwin workflow must block on macOS");
});
test("Darwin workflow requires deadline", () => {
	if (darwin?.["timeout-minutes"] !== 2)
		throw Error("Darwin workflow deadline missing");
});
test("Darwin workflow records wrapper", () => {
	if (
		darwin?.run?.trim().replace(/\s+/g, " ") !==
		'bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "darwin-live-descriptors" -- bun scripts/darwin-tooling-gate.ts'
	)
		throw Error("Darwin workflow recorder mismatch");
});
test("Linux workflow retains tooling suite", () => {
	if (
		linux?.if !== "runner.os == 'Linux'" ||
		linux.run !==
			"bun test scripts/ tools/load/ tools/bench/ tools/fuzz/ tools/interop/tests/*.test.ts"
	)
		throw Error("Linux workflow tooling changed");
});

test("Darwin tooling rejects duplicate named results", () => {
	let message = "";
	try {
		validateResult(0, good + "(pass) other [1.00ms]\n");
	} catch (error) {
		message = String(error);
	}
	if (!message.includes("Darwin tooling named result missing"))
		throw Error("Darwin tooling duplicate named results accepted");
});
