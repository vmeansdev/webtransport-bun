import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";

for (const [runtime, args] of [
	["bun", []],
	["deno", ["run", "-A"]],
]) {
	const version = execFileSync(runtime, ["--version"], {
		encoding: "utf8",
	}).trim();
	const child = spawnSync(
		runtime,
		[...args, "scripts/teardown-survey/observe.mjs"],
		{ timeout: 45000, killSignal: "SIGKILL", encoding: "utf8" },
	);
	if (child.error) throw child.error;
	assert.equal(child.status, 0, child.stderr);
	assert.doesNotMatch(
		`${child.stdout}\n${child.stderr}`,
		/panicked|fatal error|aborted/i,
	);
	assert.equal(child.stdout.trim(), "CLOSED 100");
	const events = child.stderr.split(/\r?\n/);
	const created = events.filter((line) => line === "WT_TS_FN_CREATE").length;
	const finalized = events.filter(
		(line) => line === "WT_TS_FN_FINALIZE",
	).length;
	console.log(
		JSON.stringify({
			runtime,
			version,
			created,
			finalized,
			live: created - finalized,
		}),
	);
	assert(created >= 101);
	assert.equal(finalized, created);
}
