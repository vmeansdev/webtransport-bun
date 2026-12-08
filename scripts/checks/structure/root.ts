import { resolve } from "node:path";

export const rootOverride =
	process.env.CHECK_STRUCTURE_ROOT_UNSAFE_TEST_SEAM === "1"
		? process.env.CHECK_STRUCTURE_ROOT
		: undefined;
export const ROOT = resolve(
	rootOverride ?? resolve(import.meta.dir, "../../.."),
);
