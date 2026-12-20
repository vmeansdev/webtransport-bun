// Two measurements, one boot. Publishing a baseline requires separate human review.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, release } from "node:os";
import { join } from "node:path";
import {
	benchmarkBindingFailures,
	collectBenchmarkRuns,
	gitCommit,
	gitWorkingTreeDirty,
	BENCH_DESIGN_ROUNDS as rounds,
	rustcVersion,
	sha256File,
	toolchainHash,
	validateBenchmarkRuns,
	BENCH_DESIGN_WARMUPS as warmups,
} from "../bench-lib.ts";

function identity() {
	const machine =
		process.platform === "darwin"
			? execFileSync("ioreg", ["-rd1", "-c", "IOPlatformExpertDevice"], {
					encoding: "utf8",
				}).match(/"IOPlatformUUID" = "([^"]+)"/)?.[1]
			: ["/etc/machine-id", "/proc/sys/kernel/random/boot_id"]
					.map((path) => readFileSync(path, "utf8").trim())
					.join("/");
	assert(machine && machine.length >= 32);
	const cpu = cpus();
	assert(cpu[0]);
	return createHash("sha256")
		.update(
			JSON.stringify([
				machine,
				cpu[0].model,
				cpu.length,
				release(),
				process.arch,
			]),
		)
		.digest("hex");
}

function context() {
	const data = {
		machine: identity(),
		commit: gitCommit(),
		bunVersion: Bun.version,
		rustcVersion: rustcVersion(),
	};
	assert(data.commit && data.rustcVersion);
	assert.equal(data.commit, process.env.GITHUB_SHA ?? data.commit);
	assert.equal(data.bunVersion, "1.5.0");
	assert.match(data.rustcVersion, /^rustc 1\.100\.1 /);
	assert.deepEqual(
		benchmarkBindingFailures({
			...data,
			dirtyWorkingTree: gitWorkingTreeDirty(),
			explicitMachineBinding: true,
			ciBoundRun: Boolean(process.env.GITHUB_RUN_ID),
		}),
		[],
	);
	return {
		...data,
		toolchainHash: toolchainHash(data.bunVersion, data.rustcVersion),
	};
}

const binding = context();
const out = join(".release-evidence", "paired", String(binding.commit));
mkdirSync(out, { recursive: true });
for (const role of ["capture", "comparison"]) {
	assert.deepEqual(context(), binding);
	const startedAt = new Date().toISOString();
	const runs = await collectBenchmarkRuns({ warmups, rounds });
	assert.deepEqual(validateBenchmarkRuns(runs), []);
	assert.equal(runs.length, 10);
	for (const run of runs) {
		assert.equal(run.samples.length, rounds);
		assert.equal(run.rawOutputs.length, rounds);
	}
	assert.deepEqual(context(), binding);
	const path = join(out, role + ".json");
	writeFileSync(
		path,
		JSON.stringify(
			{
				...binding,
				role,
				startedAt,
				createdAt: new Date().toISOString(),
				warmups,
				rounds,
				runs,
			},
			null,
			2,
		) + "\n",
		{ flag: "wx" },
	);
	console.log(role, sha256File(path), binding);
}
