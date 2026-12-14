import { expect, test } from "bun:test";
import { runInNewContext } from "node:vm";

// The real Bun.version is immutable. Give each startup its own module state
// so neither suppression nor the one-shot latch can leak across cases.
test("runtime warning discloses the pre-1.3.14 leak once unless suppressed", async () => {
	const build = await Bun.build({
		entrypoints: [import.meta.resolveSync("../../src/native/error-helpers.ts")],
		target: "node",
		format: "cjs",
	});
	if (!build.success) throw new AggregateError(build.logs, "warning fixture");
	const source = await build.outputs[0]!.text();
	function startup(version: string | undefined, suppress = "") {
		const messages: string[] = [];
		const context = {
			TextEncoder,
			TextDecoder,
			Bun: version === undefined ? undefined : { version },
			console: {
				error: console.error,
				warn: (message: string) => messages.push(message),
			},
			process: {
				env: { WEBTRANSPORT_SUPPRESS_RUNTIME_VERSION_WARN: suppress },
			},
			module: { exports: {} as { warnIfLeakyBunRuntime(): void } },
			require,
		};
		runInNewContext(source, context, { timeout: 1000 });
		context.module.exports.warnIfLeakyBunRuntime();
		context.module.exports.warnIfLeakyBunRuntime();
		return messages;
	}
	expect(startup("1.3.13")).toEqual([
		expect.stringMatching(/1\.3\.13.*WritableStream.*1\.3\.14/),
	]);
	for (const version of [
		"1.3.14",
		"1.4.0",
		"2.0.0",
		"1.3",
		"1.3.x",
		undefined,
	]) {
		expect(startup(version)).toEqual([]);
	}
	for (const flag of ["1", "yes", "true"]) {
		expect(startup("1.3.13", flag)).toEqual([]);
	}
});
