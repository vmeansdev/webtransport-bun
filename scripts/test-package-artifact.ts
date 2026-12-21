import { rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { buildArtifact } from "./packaging/package-artifact/build.ts";
import {
	assertChecksums,
	filesWithSuffix,
} from "./packaging/package-artifact/checksums.ts";
import { optionValues } from "./packaging/package-artifact/cli-options.ts";
import {
	npmCacheDir,
	prebuildDir,
	root,
} from "./packaging/package-artifact/config.ts";
import {
	assertPackageManifest,
	packResult,
} from "./packaging/package-artifact/manifest.ts";
import {
	smokeRuntime,
	smokeTarball,
} from "./packaging/package-artifact/smoke.ts";
import { assertProductionWasm } from "./packaging/package-artifact/wasm.ts";

export { runPackageCommand } from "./packaging/package-artifact/command.ts";
export { assertPackageManifest } from "./packaging/package-artifact/manifest.ts";
export { runBoundedWindowsTreeKill } from "./packaging/package-artifact/process-tree.ts";

process.on("exit", () => rmSync(npmCacheDir, { recursive: true, force: true }));

async function main(): Promise<void> {
	const command = process.argv[2] ?? "check";
	switch (command) {
		case "check": {
			const files = assertPackageManifest(await packResult(true));
			await assertChecksums(
				prebuildDir,
				await filesWithSuffix(prebuildDir, ".node"),
			);
			await assertProductionWasm();
			console.log(`Package manifest OK (${files.length} files)`);
			break;
		}
		case "build":
			await buildArtifact();
			break;
		case "smoke": {
			const tarball = process.argv[3];
			if (!tarball || tarball.startsWith("--"))
				throw new Error("smoke requires a tarball path");
			const requested = optionValues("--runtime");
			await smokeTarball(
				path.resolve(root, tarball),
				(requested.length > 0 ? requested : ["bun", "node", "deno"]).map(
					smokeRuntime,
				),
			);
			break;
		}
		default:
			throw new Error(`unknown command: ${command}`);
	}
}

if (
	process.argv[1] &&
	path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
	await main();
}
