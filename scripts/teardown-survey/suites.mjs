import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";

// The child emits a receipt only after the runtime returned a result.
// Bun's exit status independently gates the suites' method and depth assertions.
const tests = spawnSync(
	"bun",
	[
		"test",
		"./packages/webtransport/test/native/session/session-promise-worker-teardown.test.ts",
		"./packages/webtransport/test/native/internals/handle-promise-worker-teardown.test.ts",
	],
	{
		encoding: "utf8",
		timeout: 900000,
		killSignal: "SIGKILL",
		env: { ...process.env, WEBTRANSPORT_TEARDOWN_DENO: "1" },
	},
);
if (tests.error) throw tests.error;
process.stdout.write(tests.stdout);
process.stderr.write(tests.stderr);
assert.equal(tests.status, 0);
const receipts = tests.stdout
	.split(/\r?\n/)
	.filter((line) => line.startsWith("TEARDOWN_RESULT "));
const expected = [];
for (const runtime of ["node", "bun", "deno"]) {
	for (const side of [
		"server",
		"client",
		"client-streams",
		"read-group",
		"tls",
		"streams",
	])
		expected.push(`TEARDOWN_RESULT ${runtime} ${side}`);
}
assert.deepEqual(receipts.sort(), expected.sort());
