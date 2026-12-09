import { existsSync, readFileSync } from "node:fs";
import { TOOLCHAIN_PATH } from "./paths.ts";
import type { ReleaseToolchain } from "./types.ts";

export const EXACT_SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

export function loadToolchain(): ReleaseToolchain {
	if (!existsSync(TOOLCHAIN_PATH)) {
		throw new Error(`missing release toolchain policy: ${TOOLCHAIN_PATH}`);
	}
	const parsed = JSON.parse(
		readFileSync(TOOLCHAIN_PATH, "utf8"),
	) as ReleaseToolchain;
	if (parsed.schemaVersion !== 1) {
		throw new Error(
			`unsupported release toolchain schema: ${parsed.schemaVersion}`,
		);
	}
	for (const [tool, versions] of Object.entries(parsed)) {
		if (tool === "schemaVersion") continue;
		if (
			!Array.isArray(versions) ||
			versions.length === 0 ||
			!versions.every((version) => EXACT_SEMVER.test(String(version)))
		) {
			throw new Error(`${tool} must list one or more exact semantic versions`);
		}
	}
	return parsed;
}

export const TOOLCHAIN = loadToolchain();

export function approvedVersions(key: string): string[] {
	const mapping: Record<string, keyof ReleaseToolchain> = {
		"bun-version": "bun",
		"node-version": "node",
		"deno-version": "deno",
		"python-version": "python",
		toolchain: "rust",
	};
	const tool = mapping[key];
	return tool ? (TOOLCHAIN[tool] as string[]) : [];
}
