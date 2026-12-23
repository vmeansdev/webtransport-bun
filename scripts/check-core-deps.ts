// What the generic core links, by `cargo tree`: no language binding and no
// global allocator, and the shipped addon builds it without its test helpers.
const FORBIDDEN =
	/^(?:napi|napi-derive|napi-build|uniffi\S*|mimalloc|native) v/;

function tree(...args: string[]): string[] {
	const run = Bun.spawnSync(
		[
			"cargo",
			"tree",
			"--locked",
			"--target",
			"all",
			"--prefix",
			"none",
			...args,
		],
		{ cwd: `${import.meta.dir}/..`, stderr: "inherit" },
	);
	if (!run.success) process.exit(run.exitCode || 1);
	return run.stdout.toString().split("\n");
}

const [core, addon] = [
	tree("-p", "webtransport-core", "-e", "normal,build"),
	tree("-p", "native", "-e", "normal,build,features"),
];
const failures = [...new Set(core.filter((line) => FORBIDDEN.test(line)))].map(
	(line) => `webtransport-core links ${line}`,
);
if (!core.some((line) => line.startsWith("wtransport v")))
	failures.push(
		"webtransport-core's tree has no wtransport; is this the core?",
	);
if (addon.some((line) => line.includes('feature "test-seams"')))
	failures.push("the addon builds webtransport-core with test-seams");
if (failures.length > 0) {
	for (const failure of failures) console.error(failure);
	process.exit(1);
}
console.log("core dependency check passed");
