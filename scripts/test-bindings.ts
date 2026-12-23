#!/usr/bin/env bun
/**
 * Runs the tests of bindings/swift and bindings/python against packages that
 * are already built, with fresh certificates.
 *
 * Usage: bun scripts/test-bindings.ts <swift|swift-ios|python>
 * swift-ios runs on a simulator that is made for it and removed. PYTHON picks
 * another interpreter; without WT_PYTHON_INSTALLED it uses the source tree.
 */
import { join } from "node:path";
import { bindingCertificates } from "./binding-certificates.ts";
import { ROOT, run } from "./c-library.ts";

const LIMIT_MS = 900_000;
const swift = join(ROOT, "bindings/swift");
const python = join(ROOT, "bindings/python");

function show(command: string[], cwd: string, env = {}): void {
	const done = Bun.spawnSync(command, {
		cwd,
		env: { ...process.env, ...env },
		stdout: "inherit",
		stderr: "inherit",
		timeout: LIMIT_MS,
	});
	if (done.exitCode !== 0) {
		throw new Error(`${command[0]} exited with ${done.exitCode}`);
	}
}

/** The newest iPhone type and iOS that this Xcode has. */
function newSimulator(): string {
	const list = JSON.parse(run(["xcrun", "simctl", "list", "--json"]));
	const runtime = list.runtimes
		.filter((r: { platform: string; isAvailable: boolean }) => r.isAvailable)
		.filter((r: { platform: string }) => r.platform === "iOS")
		.at(-1);
	const type = runtime?.supportedDeviceTypes
		.filter((t: { productFamily: string }) => t.productFamily === "iPhone")
		.at(-1);
	if (!type) throw new Error("Xcode has no iPhone simulator");
	return run([
		...["xcrun", "simctl", "create", "webtransport-tests"],
		...[type.identifier, runtime.identifier],
	]).trim();
}

const what = process.argv[2];
if (what === "swift" || what === "swift-ios") {
	bindingCertificates(join(swift, "Tests/WebTransportTests/Certificates"));
}
if (what === "swift") {
	show(["swift", "test"], swift);
} else if (what === "swift-ios") {
	const simulator = newSimulator();
	try {
		show(
			[
				...["xcodebuild", "test", "-quiet", "-scheme", "WebTransport"],
				...["-destination", `id=${simulator}`],
				...["-derivedDataPath", join(swift, ".build/ios")],
			],
			swift,
		);
	} finally {
		run(["xcrun", "simctl", "delete", simulator]);
	}
} else if (what === "python") {
	const certificates = join(python, "tests/certificates");
	bindingCertificates(certificates);
	const source = process.env.WT_PYTHON_INSTALLED
		? {}
		: { PYTHONPATH: join(python, "src") };
	show(
		[
			...[process.env.PYTHON ?? "python3", "-X", "dev"],
			...["-m", "unittest", "discover", "-v", "-s", "tests"],
		],
		python,
		source,
	);
} else {
	throw new Error("which: swift, swift-ios or python");
}
console.log(`ok ${what}`);
