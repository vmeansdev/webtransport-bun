import { access, cp, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { runPackageCommand, runSmokeCommand } from "./command.ts";
import { type Runtime, smokeSourceDir } from "./config.ts";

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
				await runSmokeCommand(executable, ["--version"], {
					cwd: consumerDir,
					label: `${runtime} --version probe`,
					echoOnSuccess: false,
				});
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
			await runSmokeCommand(executable, args, {
				cwd: consumerDir,
				label: `${runtime} smoke`,
			});
		}
	} finally {
		await rm(consumerDir, { recursive: true, force: true });
	}
}
