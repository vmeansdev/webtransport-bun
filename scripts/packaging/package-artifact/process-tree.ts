import { closeSync } from "node:fs";
import { readFile } from "node:fs/promises";

export * from "../../process-tree.ts";

export function closeQuietly(fd: number | undefined): void {
	if (fd === undefined) return;
	try {
		closeSync(fd);
	} catch {
		// Best-effort cleanup for parent-side capture handles.
	}
}

export async function readCapturedText(file: string): Promise<string> {
	try {
		return await readFile(file, "utf8");
	} catch (error) {
		const code =
			typeof error === "object" && error !== null && "code" in error
				? String((error as { code?: unknown }).code)
				: "";
		if (code === "ENOENT") return "";
		throw error;
	}
}
