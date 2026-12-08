import path from "node:path";

export const root = path.resolve(import.meta.dir, "../../..");
export const outputRoot = path.join(root, ".release-evidence");
export const schemaPath = path.join(
	root,
	"docs",
	"release-evidence.schema.json",
);
export const headCommit = (await Bun.$`git rev-parse HEAD`.text()).trim();
export const requiredRecordFields = [
	"commit",
	"platform",
	"toolchain",
	"command",
	"exitCode",
	"startedAt",
	"finishedAt",
	"artifactSha256",
] as const;
