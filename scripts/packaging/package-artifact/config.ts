import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export type PackFile = { path: string };
export type PackResult = { filename?: string; files?: PackFile[] };
export type Runtime = "bun" | "node" | "deno";
export type Fingerprint = { files: string[]; sha256: Record<string, string> };

export const root = path.resolve(
	path.dirname(fileURLToPath(import.meta.url)),
	"../../..",
);
export const packageDir = path.join(root, "packages", "webtransport");
export const prebuildDir = path.join(packageDir, "prebuilds");
export const wasmDistDir = path.join(packageDir, "wasm-dist");
export const smokeSourceDir = path.join(root, "tools", "package-smoke");
export const npmCacheDir = mkdtempSync(
	path.join(tmpdir(), "webtransport-npm-cache-"),
);
export const DEFAULT_COMMAND_TIMEOUT_MS = 15 * 60_000;
export const DEFAULT_SMOKE_TIMEOUT_MS = 60_000;
export const DEFAULT_SMOKE_KILL_GRACE_MS = 250;
export const DEFAULT_SMOKE_TREE_KILL_TIMEOUT_MS = 5_000;
export const EXIT_POLL_INTERVAL_MS = 25;
