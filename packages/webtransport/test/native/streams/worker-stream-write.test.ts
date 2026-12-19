/**
 * A worker that writes stream data must not crash the process. A write's
 * chunk is copied on the worker's own thread: napi-rs 2 releases a Buffer
 * argument dropped on a runtime thread through the environment that loaded
 * the addon first, here the main thread, which deleted the worker's
 * reference on the wrong isolate (V8 "node->IsInUse()", SIGSEGV, or a Bun
 * trap). Run in a child, so a crash fails this test rather than the run.
 */
import { expect, it } from "bun:test";
import { fileURLToPath } from "node:url";
import { childResult, runChild } from "../../helpers/child.js";

const WORKER = fileURLToPath(
	new URL("../../helpers/stream-write-worker.ts", import.meta.url),
);

it("a worker's stream writes complete and leave the process running", async () => {
	const run = await runChild(
		`
await import(PUBLIC_MODULE);
const worker = new Worker(${JSON.stringify(WORKER)});
const done = new Promise((resolve) =>
	worker.addEventListener("message", (e) => resolve(e.data), { once: true }),
);
worker.postMessage({ rounds: 100, perRound: 20 });
let timer;
const result = await Promise.race([
	done,
	new Promise((resolve) => {
		timer = setTimeout(() => resolve({ timedOut: true }), 20_000);
	}),
]);
clearTimeout(timer);
worker.terminate();
// The main thread's queue is where a misrouted release would run.
await new Promise((resolve) => setTimeout(resolve, 500));
report(result);
`,
		{},
		40_000,
	);
	expect(childResult(run)).toEqual({ completed: 2000, total: 2000 });
}, 45_000);
