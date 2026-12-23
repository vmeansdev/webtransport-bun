import { positiveInt } from "./proof-helpers.ts";

// Both the full libFuzzer log and the public counter-only projection retain
// both the completion line and the final execution counter.
export function completedFuzzRun(
	stderr: string,
	seconds: number,
	durationMs: number,
): boolean {
	const done = [...stderr.matchAll(/^Done (\d+) runs in (\d+) second\(s\)$/gm)];
	const units = [
		...stderr.matchAll(/^stat::number_of_executed_units:[ \t]+(\d+)$/gm),
	];
	const runs = Number(done[0]?.[1]);
	const elapsed = Number(done[0]?.[2]);
	return (
		done.length === 1 &&
		units.length === 1 &&
		positiveInt(runs) &&
		runs === Number(units[0]?.[1]) &&
		positiveInt(elapsed) &&
		elapsed >= seconds &&
		elapsed <= Math.ceil(durationMs / 1000) &&
		durationMs >= seconds * 1000
	);
}

export function passedRustProperties(stdout: string): boolean {
	if (/^test .+ \.\.\. FAILED$/m.test(stdout)) return false;
	const running = [...stdout.matchAll(/^running (\d+) tests?$/gm)].reduce(
		(count, match) => count + Number(match[1]),
		0,
	);
	const lines = stdout.split("\n");
	const cases = lines
		.filter((line) => line.startsWith("test ") && line.endsWith(" ... ok"))
		.map((line) => line.slice("test ".length, -" ... ok".length));
	if (cases.some((name) => !name.includes("::parsers_never_panic")))
		return false;
	const names = new Set(cases);
	const summaries = lines.filter((line) => line.startsWith("test result:"));
	let passed = 0;
	for (const summary of summaries) {
		const match = /^test result: ok\. (\d+) passed; 0 failed;/.exec(summary);
		if (!match) return false;
		passed += Number(match[1]);
	}
	return (
		names.has("h3::tests::parsers_never_panic_on_random_input") &&
		names.has(
			"h3::tests::parsers_never_panic_on_structured_adversarial_input",
		) &&
		names.size === cases.length &&
		running === cases.length &&
		passed === cases.length
	);
}

const BUN_HARNESS = "WASM event decoder property harness";

export function passedBunProperties(
	stdout: string,
	stderr: string,
	bunVersions: string[],
): boolean {
	const banners = [
		...stdout.matchAll(/^bun test v(\d+\.\d+\.\d+)(?: \([a-f0-9]+\))?$/gm),
	];
	const version = banners[0]?.[1];
	if (
		banners.length !== 1 ||
		!version ||
		!bunVersions.includes(version) ||
		/^\(fail\) /m.test(stderr)
	)
		return false;
	const cases = stderr
		.split("\n")
		.filter((line) => line.startsWith("(pass) "))
		.map((line) => {
			const duration = line.endsWith("]") ? line.lastIndexOf(" [") : -1;
			const label = line.slice(
				"(pass) ".length,
				duration < 0 ? undefined : duration,
			);
			const suite = label.lastIndexOf(" > ");
			return suite < 0 ? label : label.slice(suite + 3);
		});
	const names = new Set(cases);
	const passes = [...stderr.matchAll(/^[ \t]*(\d+) pass$/gm)];
	const failures = [...stderr.matchAll(/^[ \t]*(\d+) fail$/gm)];
	const runs = [...stderr.matchAll(/^Ran (\d+) tests? across 1 file\./gm)];
	return (
		names.has(
			`${BUN_HARNESS} ignores arbitrary and malformed payloads without throwing`,
		) &&
		names.has(
			`${BUN_HARNESS} preserves host-token release on unhandled datagrams and null events`,
		) &&
		cases.every((name) => name.startsWith(BUN_HARNESS)) &&
		names.size === cases.length &&
		passes.length === 1 &&
		Number(passes[0]?.[1]) === cases.length &&
		failures.length === 1 &&
		failures[0]?.[1] === "0" &&
		runs.length === 1 &&
		Number(runs[0]?.[1]) === cases.length
	);
}
