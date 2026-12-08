import { randomUUID } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import {
	lstat,
	mkdir,
	open,
	readFile,
	realpath,
	rename,
	rm,
} from "node:fs/promises";
import path from "node:path";

import { outputRoot } from "./context.ts";
import { fail } from "./validation.ts";

export function isNodeError(error: unknown): error is NodeJS.ErrnoException {
	return error instanceof Error && "code" in error;
}

export function assertInsideOutput(targetPath: string): void {
	const resolvedRoot = path.resolve(outputRoot);
	const resolvedTarget = path.resolve(targetPath);
	if (
		resolvedTarget !== resolvedRoot &&
		!resolvedTarget.startsWith(`${resolvedRoot}${path.sep}`)
	) {
		fail(`Refusing to access a path outside ${resolvedRoot}`);
	}
}

export function resolveInsideOutput(
	relativePath: string,
	baseOutputRoot = outputRoot,
): string {
	assertInsideOutput(baseOutputRoot);
	const resolved = path.resolve(baseOutputRoot, relativePath);
	if (
		resolved !== baseOutputRoot &&
		!resolved.startsWith(`${baseOutputRoot}${path.sep}`)
	) {
		fail(`Refusing to write outside ${baseOutputRoot}`);
	}
	return resolved;
}

export async function assertRegularDirectory(
	directoryPath: string,
): Promise<void> {
	const stat = await lstat(directoryPath);
	if (stat.isSymbolicLink() || !stat.isDirectory()) {
		fail(
			`Expected a non-symlink directory inside ${outputRoot}: ${directoryPath}`,
		);
	}
}

export async function ensureSafeDirectory(
	directoryPath: string,
): Promise<void> {
	const resolvedRoot = path.resolve(outputRoot);
	const resolvedDirectory = path.resolve(directoryPath);
	assertInsideOutput(resolvedDirectory);

	try {
		await mkdir(resolvedRoot);
	} catch (error) {
		if (!isNodeError(error) || error.code !== "EEXIST") {
			throw error;
		}
	}
	await assertRegularDirectory(resolvedRoot);
	if ((await realpath(resolvedRoot)) !== resolvedRoot) {
		fail(`Evidence root must not resolve outside itself: ${resolvedRoot}`);
	}

	let current = resolvedRoot;
	const relative = path.relative(resolvedRoot, resolvedDirectory);
	for (const component of relative.split(path.sep).filter(Boolean)) {
		current = path.join(current, component);
		try {
			await mkdir(current);
		} catch (error) {
			if (!isNodeError(error) || error.code !== "EEXIST") {
				throw error;
			}
		}
		await assertRegularDirectory(current);
		const resolvedCurrent = await realpath(current);
		if (
			resolvedCurrent !== resolvedRoot &&
			!resolvedCurrent.startsWith(`${resolvedRoot}${path.sep}`)
		) {
			fail(`Directory resolves outside ${resolvedRoot}: ${current}`);
		}
	}
}

export async function assertReplaceableRegularFile(
	targetPath: string,
): Promise<void> {
	try {
		const stat = await lstat(targetPath);
		if (stat.isSymbolicLink() || !stat.isFile()) {
			fail(`Refusing to replace a non-regular evidence file: ${targetPath}`);
		}
	} catch (error) {
		if (isNodeError(error) && error.code === "ENOENT") {
			return;
		}
		throw error;
	}
}

export function normalizeSlug(slug: string): string {
	if (!/^[A-Za-z0-9._-]+$/u.test(slug)) {
		fail("Slug must match [A-Za-z0-9._-]+");
	}
	return slug;
}

export function getCommandsDir(baseOutputRoot = outputRoot): string {
	return path.join(baseOutputRoot, "commands");
}

export function getSummaryPath(baseOutputRoot = outputRoot): string {
	return path.join(baseOutputRoot, "summary.json");
}

export async function ensureOutputDirs(
	baseOutputRoot = outputRoot,
): Promise<void> {
	await ensureSafeDirectory(getCommandsDir(baseOutputRoot));
}

export async function writeJsonNew(
	targetPath: string,
	payload: unknown,
): Promise<void> {
	const resolvedTarget = path.resolve(targetPath);
	assertInsideOutput(resolvedTarget);
	await ensureSafeDirectory(path.dirname(resolvedTarget));
	let created = false;
	try {
		const handle = await open(
			resolvedTarget,
			fsConstants.O_WRONLY |
				fsConstants.O_CREAT |
				fsConstants.O_EXCL |
				fsConstants.O_NOFOLLOW,
			0o600,
		);
		created = true;
		try {
			await handle.writeFile(`${JSON.stringify(payload, null, 2)}\n`, "utf8");
			await handle.sync();
		} finally {
			await handle.close();
		}
	} catch (error) {
		if (created) {
			await rm(resolvedTarget, { force: true });
		}
		throw error;
	}
}

export async function writeJsonReplacingRegularFile(
	targetPath: string,
	payload: unknown,
): Promise<void> {
	const resolvedTarget = path.resolve(targetPath);
	assertInsideOutput(resolvedTarget);
	const parent = path.dirname(resolvedTarget);
	await ensureSafeDirectory(parent);
	await assertReplaceableRegularFile(resolvedTarget);

	const temporaryPath = path.join(
		parent,
		`.${path.basename(resolvedTarget)}.${randomUUID()}.tmp`,
	);
	try {
		await writeJsonNew(temporaryPath, payload);
		await ensureSafeDirectory(parent);
		await assertReplaceableRegularFile(resolvedTarget);
		await rename(temporaryPath, resolvedTarget);
	} finally {
		await rm(temporaryPath, { force: true });
	}
}

export async function readJson(filePath: string): Promise<unknown> {
	return JSON.parse(await readFile(filePath, "utf8"));
}
