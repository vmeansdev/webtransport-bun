import { spawnSync } from "node:child_process";
import {
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
export const PUBLISH_WORKFLOW = readFileSync(
	join(PROJECT_ROOT, ".github", "workflows", "publish.yml"),
	"utf8",
);
export const RELEASE_WORKFLOW = readFileSync(
	join(PROJECT_ROOT, ".github", "workflows", "release.yml"),
	"utf8",
);
export const TEST_WORKFLOW = readFileSync(
	join(PROJECT_ROOT, ".github", "workflows", "test.yml"),
	"utf8",
);
export const SUPPLY_CHAIN_WORKFLOW = readFileSync(
	join(PROJECT_ROOT, ".github", "workflows", "supply-chain.yml"),
	"utf8",
);
export const SOAK_WORKFLOW = readFileSync(
	join(PROJECT_ROOT, ".github", "workflows", "soak-long.yml"),
	"utf8",
);
export const LOCAL_CI_SCRIPT = readFileSync(
	join(PROJECT_ROOT, "scripts", "test_ci_local.sh"),
	"utf8",
);
export const NATIVE_BUILD_SCRIPT = readFileSync(
	join(PROJECT_ROOT, "scripts", "build-native.ts"),
	"utf8",
);
export const RELEASE_TOOLCHAIN = JSON.parse(
	readFileSync(join(PROJECT_ROOT, ".github", "release-toolchain.json"), "utf8"),
) as {
	bun: string[];
	node: string[];
	rust: string[];
	wbn: string[];
	wbnSign: string[];
	wasmBindgen: string[];
	cargoAudit: string[];
	cargoFuzz: string[];
	napiRsCli: string[];
};
export const ROOT_PACKAGE_JSON = JSON.parse(
	readFileSync(join(PROJECT_ROOT, "package.json"), "utf8"),
) as {
	scripts?: Record<string, string>;
	devDependencies?: Record<string, string>;
};
export const WEBTRANSPORT_PACKAGE_JSON = JSON.parse(
	readFileSync(
		join(PROJECT_ROOT, "packages", "webtransport", "package.json"),
		"utf8",
	),
) as {
	engines?: Record<string, string>;
};
export const PIN = "0123456789abcdef0123456789abcdef01234567";

export function createPolicyRunner() {
	const roots: string[] = [];
	const cleanup = () => {
		for (const root of roots.splice(0))
			rmSync(root, { recursive: true, force: true });
	};

	function runPolicy(workflow: string, filename = "test.yml") {
		const root = mkdtempSync(join(tmpdir(), "wt-actions-policy-"));
		roots.push(root);
		const directory = join(root, ".github", "workflows");
		mkdirSync(directory, { recursive: true });
		writeFileSync(
			join(root, ".github", "release-toolchain.json"),
			JSON.stringify({
				schemaVersion: 1,
				bun: ["1.3.9", "1.3.14", "1.4.5"],
				rust: ["1.100.1"],
				node: ["18.20.4", "20.19.0", "22.23.1"],
				deno: ["2.9.3"],
				python: ["3.12.10"],
				npm: ["11.18.0"],
				wasmBindgen: ["0.2.121"],
				cargoAudit: ["0.22.2"],
				cargoFuzz: ["0.13.1"],
				cargoLlvmCov: ["0.8.7"],
				napiRsCli: ["3.3.0"],
				playwright: ["1.65.2"],
				wbn: ["0.0.9"],
				wbnSign: ["0.3.1"],
			}),
			"utf8",
		);
		writeFileSync(join(directory, filename), workflow, "utf8");
		return spawnSync(process.execPath, ["scripts/check-actions-pinned.ts"], {
			cwd: PROJECT_ROOT,
			env: { ...process.env, CHECK_ACTIONS_PINNED_ROOT: root },
			encoding: "utf8",
		});
	}

	return { runPolicy, cleanup };
}

export function mutatePublishWorkflow(
	search: string,
	replacement: string,
): string {
	if (!PUBLISH_WORKFLOW.includes(search)) {
		throw new Error(`expected publish workflow to contain ${search}`);
	}
	return PUBLISH_WORKFLOW.replace(search, replacement);
}

export function mutatePublishWorkflowOccurrence(
	search: string,
	replacement: string,
	occurrence: number,
): string {
	let index = -1;
	for (let current = 0; current < occurrence; current += 1) {
		index = PUBLISH_WORKFLOW.indexOf(search, index + 1);
	}
	if (index < 0) {
		throw new Error(
			`expected publish workflow to contain occurrence ${occurrence} of ${search}`,
		);
	}
	return `${PUBLISH_WORKFLOW.slice(0, index)}${replacement}${PUBLISH_WORKFLOW.slice(index + search.length)}`;
}

/** A GitHub Actions expression. Built rather than written literally so the
 * `${` sigil never appears inside a plain string. */
export const gh = (body: string): string => `${"$"}{{ ${body} }}`;

export const H7_CANDIDATE_SHA = "0123456789abcdef0123456789abcdef01234567";
export const H7_CANDIDATE_REF = `refs/tags/h7-batch-delivery-${H7_CANDIDATE_SHA}`;

export function runSoakInputValidation(
	overrides: Record<string, string | undefined> = {},
) {
	const env: Record<string, string> = {};
	for (const [key, value] of Object.entries(process.env)) {
		if (value !== undefined) env[key] = value;
	}
	Object.assign(env, {
		CANDIDATE_COMMIT: "0123456789abcdef0123456789abcdef01234567",
		CANDIDATE_REF: "refs/tags/v1.0.0",
		CAMPAIGN_SEED: "seed-01",
		CONTINUITY_TOKEN: "continuity-01",
		DURATION_HOURS: "1",
		RUNNER_TYPE: "github-hosted",
		RUNNER_MODE: "shared",
		SEGMENT_INDEX: "1",
		SEGMENT_COUNT: "1",
		DATAGRAM_BATCH: "64",
		RSS_CEILING_MB: "1750",
		COMMITTED_ABORT_MB: "1500",
		WORKFLOW_REF: "refs/heads/main",
		WORKFLOW_SHA: "89abcdef0123456789abcdef0123456789abcdef",
	});
	for (const [key, value] of Object.entries(overrides)) {
		if (value === undefined) delete env[key];
		else env[key] = value;
	}
	return spawnSync("bash", ["scripts/validate-soak-inputs.sh"], {
		cwd: PROJECT_ROOT,
		env,
		encoding: "utf8",
	});
}

/** The complete fixed hosted-H7 lane tuple, valid as supplied. */
export function runH7SoakInputValidation(
	overrides: Record<string, string | undefined> = {},
) {
	return runSoakInputValidation({
		CANDIDATE_COMMIT: H7_CANDIDATE_SHA,
		CANDIDATE_REF: H7_CANDIDATE_REF,
		WORKFLOW_REF: H7_CANDIDATE_REF,
		WORKFLOW_SHA: H7_CANDIDATE_SHA,
		ACTUAL_HEAD: H7_CANDIDATE_SHA,
		DURATION_HOURS: "2",
		RUNNER_TYPE: "self-hosted",
		RUNNER_MODE: "dedicated",
		SEGMENT_INDEX: "1",
		SEGMENT_COUNT: "1",
		DATAGRAM_BATCH: "64",
		RSS_CEILING_MB: "1750",
		COMMITTED_ABORT_MB: "2200",
		...overrides,
	});
}

export function parseWorkflow(document: string): {
	on?: Record<string, unknown>;
	jobs?: Record<
		string,
		{
			needs?: string[] | string;
			if?: string;
			env?: Record<string, string>;
			steps?: Array<Record<string, unknown>>;
			strategy?: {
				matrix?: {
					os?: string[];
					bun?: string[];
					language?: string[];
					include?: Array<Record<string, unknown>>;
				};
			};
		}
	>;
} {
	return Bun.YAML.parse(document) as ReturnType<typeof parseWorkflow>;
}
