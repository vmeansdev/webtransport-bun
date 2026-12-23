import { describe, expect, test } from "bun:test";
import {
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const SCRIPT = resolve(import.meta.dir, "check-tracked-hygiene.sh");

function runStdin(paths: string[]) {
	const proc = Bun.spawnSync(["bash", SCRIPT, "--stdin"], {
		stdin: new TextEncoder().encode(`${paths.join("\n")}\n`),
	});
	return {
		code: proc.exitCode,
		stderr: proc.stderr.toString(),
	};
}

describe("check-tracked-hygiene", () => {
	test("R5E27 keeps hosted soak sidecars out of source status without masking edits", () => {
		const dir = mkdtempSync(join(tmpdir(), "soak-git-"));
		try {
			const env = Object.fromEntries(
				Object.entries(process.env).filter(([k]) => !k.startsWith("GIT_")),
			);
			const git = (...args: string[]) => {
				const result = Bun.spawnSync(["git", ...args], {
					env,
					cwd: dir,
					timeout: 5000,
				});
				if (result.exitCode !== 0) throw new Error(result.stderr.toString());
				return result.stdout.toString();
			};
			git("init", "-q");
			writeFileSync(
				join(dir, ".gitignore"),
				readFileSync(resolve(import.meta.dir, "../.gitignore")),
			);
			mkdirSync(join(dir, "tools/load"), { recursive: true });
			writeFileSync(join(dir, "tools/load/soak-addon.ts"), "before\n");
			git("add", "-f", ".gitignore", "tools/load/soak-addon.ts");
			git(
				"-c",
				"user.name=fixture",
				"-c",
				"user.email=fixture@example.invalid",
				"-c",
				"commit.gpgsign=false",
				"-c",
				"core.hooksPath=empty-hooks",
				"commit",
				"-qm",
				"fixture",
			);
			const prefix = "tools/load/soak-artifacts-seg-01-of-01";
			writeFileSync(join(dir, prefix + ".samples.jsonl"), "");
			writeFileSync(join(dir, prefix + ".samples.jsonl.heap-types.jsonl"), "");
			expect(
				git("status", "--porcelain"),
				"no false dirty tree from diagnostic sidecars",
			).toBe("");
			writeFileSync(join(dir, prefix + ".json"), "unrelated");
			expect(git("status", "--porcelain", "--untracked-files=all")).toContain(
				"?? " + prefix + ".json",
			);
			writeFileSync(join(dir, "tools/load/soak-addon.ts"), "after\n");
			expect(git("status", "--porcelain")).toContain(
				" M tools/load/soak-addon.ts",
			);
		} finally {
			rmSync(dir, { recursive: true, force: true });
		}
	});

	test("accepts ordinary product, test and fixture paths", () => {
		const result = runStdin([
			"packages/webtransport/src/index.ts",
			"docs/OPERATIONS.md",
			"docs/release-evidence.schema.json",
			"docs/release-evidence-manifest.json",
			"docs/release-evidence-manifest.schema.json",
			"tools/load/fixtures/run.jsonl",
			"packages/webtransport/test/data/events.jsonl",
			"crates/native/tests/frames.jsonl",
			".gitignore",
		]);
		expect(result.code).toBe(0);
	});

	test.each([
		".release-evidence/iwa/evidence.json",
		".bench-evidence/bench-sink-idle.json",
		".scratch/feature/spec.md",
		"docs/superpowers/plans/plan.md",
		"session-transcript.jsonl",
		"tools/load/run-log.jsonl",
		"docs/notes/agent.jsonl",
	])("refuses %s", (path) => {
		const result = runStdin(["README.md", path]);
		expect(result.code).toBe(1);
		expect(result.stderr).toContain(path);
		expect(result.stderr).not.toContain("README.md");
	});

	test.each([
		".release-evidence/x.json",
		".release-evidence/é.json",
		"logs/é.jsonl",
		...(process.platform === "win32"
			? []
			: ["logs/a\tb.jsonl", ".scratch/a\nb"]),
	])("checks staged path %j even when Git quotes it", (path) => {
		const dir = mkdtempSync(join(tmpdir(), "wtb-hygiene-"));
		try {
			const env = { ...process.env };
			for (const key of [
				"GIT_DIR",
				"GIT_WORK_TREE",
				"GIT_INDEX_FILE",
				"GIT_COMMON_DIR",
				"GIT_OBJECT_DIRECTORY",
				"GIT_ALTERNATE_OBJECT_DIRECTORIES",
			])
				delete env[key];
			const git = (...args: string[]) => {
				const p = Bun.spawnSync(["git", ...args], { cwd: dir, env });
				if (p.exitCode !== 0) throw new Error(p.stderr.toString());
			};
			const write = (rel: string) => {
				mkdirSync(dirname(join(dir, rel)), { recursive: true });
				writeFileSync(join(dir, rel), "x\n");
			};
			git("init", "-q");
			git("config", "core.quotePath", "true");
			write("README.md");
			write("test/data/é.jsonl");
			git("add", "-f", "README.md", "test/data/é.jsonl");
			const clean = Bun.spawnSync(["bash", SCRIPT], { cwd: dir, env });
			expect(clean.exitCode).toBe(0);
			write(path);
			git("add", "-f", path);
			const dirty = Bun.spawnSync(["bash", SCRIPT], { cwd: dir, env });
			expect(dirty.exitCode, "staged path must be refused").toBe(1);
			const diagnostic = dirty.stderr.toString();
			expect(diagnostic).toContain(
				path.replaceAll("\n", "\\n").replaceAll("\t", "\\t"),
			);
			expect(diagnostic).not.toContain("README.md");
			expect(diagnostic).not.toContain("test/data/é.jsonl");
		} finally {
			rmSync(dir, { recursive: true, force: true });
		}
	});
});
