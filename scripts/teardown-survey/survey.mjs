import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { promisify } from "node:util";

function operations(name, count) {
	const ops = readFileSync(new URL(name, import.meta.url), "utf8")
		.trim()
		.split(",");
	assert.equal(ops.length, count);
	assert.equal(new Set(ops).size, count);
	return ops;
}

const all = operations("ops.txt", 44);
const io = operations("io-ops.txt", 16);
assert(io.every((op) => all.includes(op)));
const jobs = [];
for (const mode of ["term", "noterm", "workerexit"]) {
	for (const op of mode === "term" ? all : io) {
		for (let rep = 1; rep <= 5; rep++) jobs.push({ mode, op, rep });
	}
}
assert.equal(jobs.length, 380);
if (process.argv[2] === "--list") {
	console.log(JSON.stringify(jobs));
	process.exit(0);
}
const addons = readdirSync("crates/native").filter((name) =>
	/^webtransport-native\..+\.node$/.test(name),
);
assert.equal(addons.length, 1);
const addon = resolve("crates/native", addons[0]);
const run = promisify(execFile);
let passed = 0;
async function lane() {
	while (jobs.length) {
		const job = jobs.shift();
		const { mode, op } = job;
		try {
			const { stdout, stderr } = await run(
				process.execPath,
				["scripts/teardown-survey/run.mjs", op],
				{
					timeout: 45000,
					killSignal: "SIGKILL",
					env: {
						...process.env,
						WEBTRANSPORT_NATIVE_ADDON_PATH: addon,
						WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
						NOTERM: mode === "noterm" ? "1" : "",
						WORKEREXIT: mode === "workerexit" ? "1" : "",
					},
				},
			);
			assert.doesNotMatch(
				`${stdout}\n${stderr}`,
				/panicked|fatal error|check failed|aborted|segmentation fault|WORKER-ERROR|TIMEOUT/i,
			);
			const lines = stdout.trim().split(/\r?\n/);
			assert.equal(
				lines.at(-1),
				mode === "noterm" ? "NOTERM-SURVIVED" : "SURVIVED",
			);
			if (mode === "workerexit") assert(lines.includes("WORKER-SELF-EXITED"));
			const evidence = lines.filter((line) => line.startsWith("INFLIGHT "));
			assert.equal(evidence.length, 1);
			const inflight = JSON.parse(evidence[0].slice(9));
			console.log(JSON.stringify({ ...job, inflight, passed: true }));
			passed++;
		} catch (error) {
			console.error(job, error);
		}
	}
}
await Promise.all(Array.from({ length: 3 }, lane));
assert.equal(passed, 380);
