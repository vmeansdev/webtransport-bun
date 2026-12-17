import { access, cp, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { runPackageCommand, runSmokeCommand } from "./command.ts";
import { type Runtime, smokeSourceDir } from "./config.ts";

export function verifyRuntime(
	runtime: Runtime,
	stdout: string,
	expectedNode?: string,
) {
	const version = stdout.trim().split(/\r?\n/)[0] ?? "";
	const patterns = {
		bun: /^(\d+\.\d+\.\d+)$/,
		node: /^v(\d+\.\d+\.\d+)$/,
		deno: /^deno (\d+\.\d+\.\d+)(?: \(.*\))?$/,
	};
	const observed = patterns[runtime].exec(version)?.[1];
	const pinned = expectedNode
		? { bun: "1.4.5", node: expectedNode, deno: "2.9.3" }[runtime]
		: undefined;
	if (!observed || (pinned && observed !== pinned))
		throw new Error(
			`unexpected ${runtime} version: ${version}, expected ${pinned ?? "runtime version"}`,
		);
}

export function verifySmoke(runtime: Runtime, stdout: string) {
	const marker = `${runtime} exact-package import + datagram + uni + bidi smoke OK`;
	const lines = stdout.trimEnd().split(/\r?\n/);
	if (
		lines.at(-1) !== marker ||
		lines.filter((line) => line.endsWith(" smoke OK")).length !== 1
	)
		throw new Error(`missing or ambiguous ${runtime} smoke completion`);
}

export function smokeRuntime(runtime: string): Runtime {
	if (runtime !== "bun" && runtime !== "node" && runtime !== "deno")
		throw new Error(`unsupported smoke runtime: ${runtime}`);
	return runtime;
}

export async function smokeTarball(
	tarball: string,
	runtimes: Runtime[],
): Promise<void> {
	await access(tarball);
	const consumerDir = await mkdtemp(
		path.join(tmpdir(), "webtransport-consumer-"),
	);
	try {
		await writeFile(
			path.join(consumerDir, "package.json"),
			'{"private":true,"type":"module"}\n',
			"utf8",
		);
		await runPackageCommand(
			"npm",
			[
				"install",
				"--ignore-scripts",
				"--no-audit",
				"--no-fund",
				path.resolve(tarball),
			],
			{ cwd: consumerDir, echoOutput: true, label: "npm install" },
		);
		await cp(smokeSourceDir, path.join(consumerDir, "smoke"), {
			recursive: true,
		});
		for (const runtime of runtimes) {
			const executable =
				runtime === "deno"
					? (process.env.WEBTRANSPORT_DENO_COMMAND ?? runtime)
					: runtime;
			try {
				const version = await runSmokeCommand(executable, ["--version"], {
					cwd: consumerDir,
					label: `${runtime} --version probe`,
					echoOnSuccess: false,
				});
				verifyRuntime(
					runtime,
					version,
					process.env.WEBTRANSPORT_PACKAGE_MATRIX_NODE,
				);
			} catch (error) {
				const detail = error instanceof Error ? error.message : String(error);
				throw new Error(
					`${runtime} is required for the exact-package smoke gate\n${detail}`,
				);
			}
			const args =
				runtime === "deno"
					? ["run", "-A", "--node-modules-dir=manual", "smoke/deno.ts"]
					: [`smoke/${runtime}.mjs`];
			const stdout = await runSmokeCommand(executable, args, {
				cwd: consumerDir,
				label: `${runtime} smoke`,
			});
			verifySmoke(runtime, stdout);
		}
	} finally {
		await rm(consumerDir, { recursive: true, force: true });
	}
}
