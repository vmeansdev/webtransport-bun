import { existsSync, readFileSync } from "node:fs";
import { relative } from "node:path";
import { ROOT, STATUS_PATH } from "./inputs.ts";
import type { ReleaseStatus } from "./types.ts";

export type Violation = { location: string; message: string };
export const violations: Violation[] = [];

export function report(location: string, message: string): void {
	// Violation locations are repo-relative paths consumed by tests and CI
	// logs; keep them platform-stable (Windows `relative()` yields backslashes).
	violations.push({ location: location.replaceAll("\\", "/"), message });
}

export function readText(path: string): string | undefined {
	if (!existsSync(path)) {
		report(
			relative(ROOT, path),
			"required documentation-truth input is missing",
		);
		return undefined;
	}
	return readFileSync(path, "utf8");
}

export function readStatus(): ReleaseStatus | undefined {
	const text = readText(STATUS_PATH);
	if (text === undefined) return undefined;
	try {
		return JSON.parse(text) as ReleaseStatus;
	} catch (error) {
		report(
			relative(ROOT, STATUS_PATH),
			`must contain valid JSON: ${error instanceof Error ? error.message : String(error)}`,
		);
		return undefined;
	}
}

export function asArray<T>(value: unknown, location: string): T[] {
	if (!Array.isArray(value)) {
		report(location, "must be an array");
		return [];
	}
	return value as T[];
}
