import { resolve } from "node:path";

export const ROOT = resolve(
	process.env.CHECK_ACTIONS_PINNED_ROOT ??
		resolve(import.meta.dir, "..", "..", ".."),
);
export const WORKFLOW_DIR = resolve(ROOT, ".github", "workflows");
export const TOOLCHAIN_PATH = resolve(
	ROOT,
	".github",
	"release-toolchain.json",
);
