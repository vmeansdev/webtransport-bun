import { describe, expect, test } from "bun:test";
import {
	chmodSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

type WorkflowStep = { name?: string; run?: string };
type SoakWorkflow = { jobs: { soak: { steps: WorkflowStep[] } } };
const root = join(import.meta.dir, "../..");
const workflow = Bun.YAML.parse(
	readFileSync(join(root, ".github/workflows/soak-long.yml"), "utf8"),
) as SoakWorkflow;
function step(name: string | RegExp): string {
	const matches = workflow.jobs.soak.steps.filter(
		(s) =>
			s.name &&
			(typeof name === "string" ? s.name === name : name.test(s.name)),
	);
	if (matches.length !== 1 || typeof matches[0]?.run !== "string")
		throw Error("missing or ambiguous executable step " + name);
	return matches[0].run;
}
const commands = [
	"jq",
	"sha256sum",
	"cut",
	"mkdir",
	"find",
	"cp",
	"env",
	"seq",
	"wc",
	"tr",
];
const commandPaths = commands.map((name) => [name, Bun.which(name)] as const);
// These executable workflow probes run on Linux CI. Missing tools must fail
// there so the mutation suite cannot silently certify a skipped test.
if (
	process.env.CI &&
	process.platform === "linux" &&
	commandPaths.some(([, path]) => !path)
) {
	throw Error(
		"missing Linux soak workflow prerequisites: " +
		commandPaths.filter(([, path]) => !path).map(([name]) => name).join(", "),
	);
}

function shell(
	script: string,
	dir: string,
	extra: Record<string, string> = {},
) {
	const r = spawnSync("/bin/bash", ["-ec", script], {
		cwd: dir,
		encoding: "utf8",
		timeout: 5000,
		killSignal: "SIGKILL",
		env: {
			PATH: join(dir, "bin"),
			HOME: dir,
			GITHUB_WORKSPACE: dir,
			RUNNER_TEMP: dir,
			GITHUB_ENV: join(dir, "env"),
			INPUT_DURATION_HOURS: "2",
			INPUT_RUNNER_TYPE: "self-hosted",
			INPUT_SEGMENT_COUNT: "1",
			INPUT_SEGMENT_INDEX: "1",
			PREVIOUS_FINAL_HASH: "",
			GITHUB_REPOSITORY: "offline/test",
			CANDIDATE_COMMIT: "a".repeat(40),
			CAMPAIGN_SEED: "seed",
			CONTINUITY_TOKEN: "token",
			DURATION_HOURS: "24",
			SEGMENT_INDEX: "2",
			SEGMENT_COUNT: "2",
			...extra,
		},
	});
	if (r.error || r.signal || r.status === null)
		throw Error("offline shell failed to terminate");
	return r;
}
function isolated(fn: (dir: string) => void) {
	const dir = mkdtempSync(join(tmpdir(), "soak-workflow-"));
	try {
		mkdirSync(join(dir, "tools/load"), { recursive: true });
		const bin = join(dir, "bin");
		mkdirSync(bin);
		for (const [name, path] of commandPaths) {
			if (!path) throw Error("missing allowed command " + name);
			symlinkSync(path, join(bin, name));
		}
		const fake = (name: string, body: string) => {
			writeFileSync(join(bin, name), "#!/bin/bash\n" + body);
			chmodSync(join(bin, name), 0o755);
		};
		fake(
			"git",
			'[[ "$1" == rev-parse && "$2" == HEAD ]] || exit 9\nprintf "%s\\n" "$CANDIDATE_COMMIT"\n',
		);
		fake(
			"bun",
			`if [[ "\${FORBID_BUN:-}" == 1 ]]; then echo "unexpected verifier call" >&2; exit 37; fi
if [[ "\${1:-}" != tools/load/soak-addon.ts ]]; then exit 9; fi
if [[ "\${2:-}" == verify-segment ]]; then printf '%s\\n' "$HASH_OUTPUT"; exit "$HASH_CODE"; fi
[[ $# == 1 ]] || exit 9
printf '%s\\n' "$WEBTRANSPORT_DATAGRAM_BATCH" "$SOAK_RSS_CEIL_MB"
`,
		);
		fake(
			"gh",
			`if [[ "$*" == *--paginate* ]]; then
 printf '{"artifacts":[{"id":7,"name":"soak-segment-24h-%s-seg01of02","expired":false,"created_at":"2026-02-01"},{"id":6,"name":"soak-segment-24h-%s-seg01of02","expired":false,"created_at":"2026-01-01"},{"id":9,"name":"wrong","expired":false,"created_at":"2026-03-01"},{"id":8,"name":"soak-segment-24h-%s-seg01of02","expired":true,"created_at":"2026-04-01"}]}\\n' "$CANDIDATE_COMMIT" "$CANDIDATE_COMMIT" "$CANDIDATE_COMMIT"
elif [[ "$*" == *artifacts/7/zip* ]]; then printf archive
else echo "wrong artifact: $*" >&2; exit 9; fi
`,
		);
		fake(
			"unzip",
			'[[ "$1" == -q && "$3" == -d ]] || exit 9\ncp "$RUNNER_TEMP/record" "$4/soak-artifacts-seg-01.json"\n',
		);
		writeFileSync(join(dir, "env"), "");
		fn(dir);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}
describe.skipIf(
	process.platform === "win32" || commandPaths.some(([, path]) => !path),
)("offline soak workflow", () => {
	test("predecessor hash validation and export", () =>
		isolated((dir) => {
			const digest = "0".repeat(64);
			const tokenHash = new Bun.CryptoHasher("sha256")
				.update("token")
				.digest("hex");
			writeFileSync(
				join(dir, "record"),
				JSON.stringify({
					status: "pass",
					candidateCommit: "a".repeat(40),
					actualCommit: "a".repeat(40),
					seed: "seed",
					continuityTokenDigest: tokenHash,
					segmentIndex: 1,
					segmentCount: 2,
					durationSeconds: 43200,
				}),
			);
			for (const [output, code, expected, exported] of [
				[digest, 0, 0, "PREVIOUS_FINAL_HASH=" + digest + "\n"],
				["bad", 0, 1, ""],
				[digest, 2, 2, ""],
			] as const) {
				writeFileSync(join(dir, "env"), "");
				const r = shell(
					step("Resolve previous segment artifact automatically"),
					dir,
					{ HASH_OUTPUT: output, HASH_CODE: String(code) },
				);
				expect(
					[r.status, readFileSync(join(dir, "env"), "utf8")],
					"predecessor hash validation and export",
				).toEqual([expected, exported]);
			}
		}));
	test("soak batch reaches process", () =>
		isolated((dir) => {
			const r = shell(step(/^Soak \(/), dir, {
				INPUT_DATAGRAM_BATCH: "32",
				INPUT_RSS_CEILING_MB: "512",
				INPUT_CANDIDATE_COMMIT: "a".repeat(40),
				INPUT_CANDIDATE_REF: "ref",
			});
			expect(r.status, r.stderr).toBe(0);
			expect(
				r.stdout.trim().split("\n").at(-2),
				"soak batch reaches process",
			).toBe("32");
		}));
	test("soak RSS ceiling reaches process", () =>
		isolated((dir) => {
			const r = shell(step(/^Soak \(/), dir, {
				INPUT_DATAGRAM_BATCH: "32",
				INPUT_RSS_CEILING_MB: "512",
				INPUT_CANDIDATE_COMMIT: "a".repeat(40),
				INPUT_CANDIDATE_REF: "ref",
			});
			expect(r.status, r.stderr).toBe(0);
			expect(
				r.stdout.trim().split("\n").at(-1),
				"soak RSS ceiling reaches process",
			).toBe("512");
		}));
	function download(dir: string) {
		writeFileSync(join(dir, "record"), '{"segment":1}');
		writeFileSync(
			join(dir, "tools/load/soak-artifacts-seg-02.json"),
			'{"segment":2}',
		);
		return shell(step("Download prior campaign segment artifacts"), dir);
	}
	test("download locates predecessor artifact", () =>
		isolated((dir) => {
			const r = download(dir);
			expect(r.status, "predecessor download succeeds: " + r.stderr).toBe(0);
		}));
	test("download excludes unrelated and expired artifacts", () =>
		isolated((dir) => {
			const r = download(dir);
			expect(r.status, r.stderr).toBe(0);
			expect(
				readFileSync(
					join(dir, "tools/load/aggregate-input/soak-segment-01.json"),
					"utf8",
				),
				"download selects matching artifact",
			).toBe('{"segment":1}');
		}));
	test("download selects newest matching artifact", () =>
		isolated((dir) => {
			const r = download(dir);
			expect(r.status, r.stderr).toBe(0);
			expect(
				readFileSync(
					join(dir, "tools/load/aggregate-input/soak-segment-01.json"),
					"utf8",
				),
				"download selects latest artifact",
			).toBe('{"segment":1}');
		}));
	test.each([
		"5376",
		"5377",
	])("%s segment shell rejects invalid evidence", (id) =>
		isolated((dir) => {
			const classes = [
				"datagram-echo",
				"uni-echo",
				"bidi-echo",
				"stream-reset",
				"stop-sending",
				"idle-peers",
				"overload",
				"reconnect-churn",
				"cert-rotation",
			];
			const fixture = {
				requiredOperationClasses: classes,
				observedOperationCounts: Object.fromEntries(classes.map((x) => [x, 1])),
				baselineMetrics: { heapUsedMb: 1, sockets: 1 },
				finalMetrics: { heapUsedMb: 1, sockets: 1 },
			};
			if (id === "5376") fixture.observedOperationCounts["stop-sending"] = 0;
			else fixture.baselineMetrics.sockets = -1;
			writeFileSync(
				join(dir, "tools/load/soak-artifacts-seg-01.json"),
				JSON.stringify(fixture),
			);
			const r = shell(step("Validate segment evidence contract"), dir, {
				FORBID_BUN: "1",
			});
			expect(
				[r.status, r.stderr],
				id + " invalid evidence rejected before verifier",
			).toEqual([1, ""]);
		}));
});
