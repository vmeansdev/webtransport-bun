import { expect, test } from "bun:test";
import { runChild, childResult } from "../helpers/child.js";

test("the child deadline interrupts an open pipe before waiting for EOF", async () => {
	await expect(runChild("await Bun.sleep(20000);", {}, 200)).rejects.toThrow(
		"child did not exit within 200ms",
	);
}, 5000);

test("child output larger than the pipe buffer drains during execution", async () => {
	const run = await runChild(
		'console.log("a".repeat(1048576));console.error("b".repeat(1048576));report(7);',
		{},
		8000,
	);
	expect(childResult(run)).toBe(7);
	expect(run.stdout).toContain("a".repeat(1048576));
	expect(run.stderr).toContain("b".repeat(1048576));
}, 10000);
