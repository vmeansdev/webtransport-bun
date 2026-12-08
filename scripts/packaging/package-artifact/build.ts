import { readdir, rm } from "node:fs/promises";
import path from "node:path";
import {
	assertChecksums,
	assertReleasePrebuildTargets,
	copyAndVerifyPrebuilds,
	filesWithSuffix,
	sha256,
} from "./checksums.ts";
import { optionValue, optionValues } from "./cli-options.ts";
import { runPackageCommand } from "./command.ts";
import {
	type Fingerprint,
	packageDir,
	prebuildDir,
	type Runtime,
	root,
	wasmDistDir,
} from "./config.ts";
import { assertPackageManifest, packResult } from "./manifest.ts";
import { smokeTarball } from "./smoke.ts";
import { assertProductionWasm, finalizeProductionWasm } from "./wasm.ts";

export async function buildOutputs(): Promise<void> {
	await rm(path.join(packageDir, "dist"), { recursive: true, force: true });
	await rm(wasmDistDir, { recursive: true, force: true });
	await runPackageCommand("bun", ["run", "build"], {
		cwd: packageDir,
		echoOutput: true,
	});
	await runPackageCommand(
		"bash",
		[path.join(root, "crates", "wasm", "build-wasm.sh"), "dist"],
		{ cwd: root, echoOutput: true },
	);
	await finalizeProductionWasm();
	await assertProductionWasm();
}

export async function fingerprint(): Promise<Fingerprint> {
	const files = assertPackageManifest(await packResult(true));
	const hashes: Record<string, string> = {};
	for (const file of files)
		hashes[file] = await sha256(path.join(packageDir, file));
	return { files, sha256: hashes };
}

export function assertSameFingerprint(
	first: Fingerprint,
	second: Fingerprint,
): void {
	const firstJson = JSON.stringify(first);
	const secondJson = JSON.stringify(second);
	if (firstJson !== secondJson) {
		const changed = [...new Set([...first.files, ...second.files])].filter(
			(file) => first.sha256[file] !== second.sha256[file],
		);
		throw new Error(
			`artifact is not reproducible; logical contents changed: ${changed.join(", ") || "manifest differs"}`,
		);
	}
}
export async function buildArtifact(): Promise<void> {
	await copyAndVerifyPrebuilds(optionValue("--prebuilds-dir"));
	if (process.argv.includes("--require-release-targets")) {
		await assertReleasePrebuildTargets();
	}
	await buildOutputs();
	const first = await fingerprint();
	if (process.argv.includes("--verify-reproducible")) {
		await buildOutputs();
		const second = await fingerprint();
		assertSameFingerprint(first, second);
		console.log(
			"Reproducibility OK (logical manifest and file hashes match; archive timestamps are intentionally ignored)",
		);
	}

	for (const entry of await readdir(packageDir)) {
		if (entry.endsWith(".tgz"))
			await rm(path.join(packageDir, entry), { force: true });
	}
	const packed = await packResult(false);
	assertPackageManifest(packed);
	await assertChecksums(
		prebuildDir,
		await filesWithSuffix(prebuildDir, ".node"),
	);
	await assertProductionWasm();
	const filename = packed.filename;
	if (!filename)
		throw new Error("npm pack did not report the tarball filename");
	const tarball = path.join(packageDir, filename);
	const requested = optionValues("--runtime");
	const runtimes = requested.map((runtime) => {
		if (runtime !== "bun" && runtime !== "node" && runtime !== "deno") {
			throw new Error(`unsupported smoke runtime: ${runtime}`);
		}
		return runtime;
	}) as Runtime[];
	if (process.argv.includes("--smoke") && runtimes.length === 0) {
		runtimes.push("bun", "node", "deno");
	}
	if (runtimes.length > 0) await smokeTarball(tarball, runtimes);
	console.log(`ARTIFACT_PATH=${tarball}`);
}
