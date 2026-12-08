import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { cp, mkdir, readdir, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { runPackageCommand } from "./command.ts";
import { prebuildDir, root } from "./config.ts";

export async function sha256(file: string): Promise<string> {
	return createHash("sha256")
		.update(await readFile(file))
		.digest("hex");
}

export async function filesWithSuffix(
	dir: string,
	suffix: string,
): Promise<string[]> {
	if (!existsSync(dir)) return [];
	return (await readdir(dir, { withFileTypes: true }))
		.filter((entry) => entry.isFile() && entry.name.endsWith(suffix))
		.map((entry) => entry.name)
		.sort();
}

export async function writeChecksums(
	dir: string,
	files: string[],
): Promise<void> {
	const lines: string[] = [];
	for (const file of files) {
		lines.push(`${await sha256(path.join(dir, file))}  ${file}`);
	}
	await writeFile(
		path.join(dir, "SHA256SUMS"),
		`${lines.join("\n")}\n`,
		"utf8",
	);
}

export async function assertChecksums(
	dir: string,
	files: string[],
): Promise<void> {
	const checksumPath = path.join(dir, "SHA256SUMS");
	const lines = (await readFile(checksumPath, "utf8"))
		.trim()
		.split("\n")
		.filter(Boolean);
	const expectedNames = new Set(files);
	if (lines.length !== files.length) {
		throw new Error(
			`${checksumPath} does not cover exactly ${files.length} files`,
		);
	}
	for (const line of lines) {
		const match = /^([a-f0-9]{64}) {2}(.+)$/.exec(line);
		const checksum = match?.[1];
		const file = match?.[2];
		if (!checksum || !file || !expectedNames.delete(file)) {
			throw new Error(`invalid or unexpected checksum line: ${line}`);
		}
		if ((await sha256(path.join(dir, file))) !== checksum) {
			throw new Error(`checksum mismatch: ${path.join(dir, file)}`);
		}
	}
	if (expectedNames.size > 0) {
		throw new Error(
			`checksum entries missing: ${[...expectedNames].join(", ")}`,
		);
	}
}

export async function copyAndVerifyPrebuilds(
	sourceArg?: string,
): Promise<void> {
	const localNativeDir = path.join(root, "crates", "native");
	const source = sourceArg ? path.resolve(root, sourceArg) : localNativeDir;
	let binaries = await filesWithSuffix(source, ".node");
	if (binaries.length === 0 && !sourceArg) {
		await runPackageCommand("bun", ["run", "build:native"], {
			cwd: root,
			echoOutput: true,
		});
		binaries = await filesWithSuffix(source, ".node");
	}
	if (binaries.length === 0) {
		throw new Error(`no native prebuilds found in ${source}`);
	}

	if (path.resolve(source) !== path.resolve(prebuildDir)) {
		await rm(prebuildDir, { recursive: true, force: true });
		await mkdir(prebuildDir, { recursive: true });
		for (const binary of binaries) {
			await cp(path.join(source, binary), path.join(prebuildDir, binary));
		}
	}
	const packagedBinaries = await filesWithSuffix(prebuildDir, ".node");
	await writeChecksums(prebuildDir, packagedBinaries);
	await assertChecksums(prebuildDir, packagedBinaries);
}

export async function assertReleasePrebuildTargets(): Promise<void> {
	const binaries = await filesWithSuffix(prebuildDir, ".node");
	const required: Array<[string, RegExp]> = [
		["macOS arm64", /^webtransport-native\.darwin-arm64\.node$/],
		["macOS x64", /^webtransport-native\.darwin-x64\.node$/],
		["Linux x64", /^webtransport-native\.linux-x64(?:-(?:gnu|musl))?\.node$/],
		["Windows x64", /^webtransport-native\.win32-x64(?:-msvc)?\.node$/],
	];
	const missing = required
		.filter(([, pattern]) => !binaries.some((binary) => pattern.test(binary)))
		.map(([target]) => target);
	if (missing.length > 0) {
		throw new Error(`release prebuild set is missing: ${missing.join(", ")}`);
	}
}
