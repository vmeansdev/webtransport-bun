/** Fault-matrix, provenance and content-allowlist proofs for release evidence. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	type RegisteredClaim,
	validateClaimProof,
} from "../../../../scripts/release-claims.ts";
import { faultMatrix } from "../../../../scripts/release-evidence/claims/fault-proof.ts";
import {
	contentProblems,
	opaqueRunReason,
} from "../../../../scripts/release-evidence-content.ts";
import { scrubFile } from "../../../../scripts/release-evidence-lib.ts";
import { sanitizeReport } from "../../../../tools/interop/evidence-report.ts";
import { RELEASE_FAULT_PROFILES } from "../../../../tools/interop/udp-fault-proxy.ts";

import {
	cleanupTemp,
	commandRecord,
	fuzzSmoke,
	iwaEvidence,
	iwaEvidencePair,
	nativeGates,
	PROJECT_ROOT,
	playwrightReport,
	REPO,
} from "../helpers/release-evidence-setup.ts";

// Lifecycle tests spawn the CLI, git and the fake gh many times; Windows
// runners need far more than the 5 s default.
setDefaultTimeout(60_000);

afterEach(cleanupTemp);

/** A claim as the committed docs/release-claims.json registers it. */
function committedClaim(id: string): RegisteredClaim {
	const registry = JSON.parse(
		readFileSync(join(PROJECT_ROOT, "docs", "release-claims.json"), "utf8"),
	) as { claims: RegisteredClaim[] };
	const found = registry.claims.find((claim) => claim.id === id);
	if (!found) throw new Error(`registered claim ${id} is missing`);
	return found;
}

// ---- fault matrix ----------------------------------------------------------

/** The shape tools/interop/tests/fault-matrix.spec.ts writes. */
function faultMatrixEvidence(commit: string) {
	return {
		schemaVersion: 1,
		status: "passed",
		sourceCommit: commit,
		startedAt: "2026-10-30T10:00:00.000Z",
		finishedAt: "2026-10-30T10:01:00.000Z",
		scenarios: RELEASE_FAULT_PROFILES.map((profile) => ({
			profile: structuredClone(profile),
			stats: {
				seen: 120,
				forwarded: profile.lossRate
					? 111
					: profile.blackHole
						? 106
						: profile.burstLoss
							? 117
							: profile.duplicateRate
								? 127
								: 120,
				dropped: profile.lossRate
					? 9
					: profile.blackHole
						? 14
						: profile.burstLoss
							? 3
							: 0,
				duplicated: profile.duplicateRate ? 7 : 0,
				delayed:
					profile.delayMs || profile.jitterMs
						? 120
						: profile.reorderRate
							? 8
							: 0,
				reordered: profile.reorderRate ? 8 : 0,
				blackHoled: profile.blackHole ? 14 : 0,
				burstDropped: profile.burstLoss ? 3 : 0,
			},
			payload: `fault-matrix-${profile.name}`,
			durationMs: 2345,
		})),
	};
}

describe("fault-matrix proof", () => {
	const commit = "0123456789abcdef0123456789abcdef01234567";
	const claim = committedClaim("fault-matrix");
	const encode = (value: unknown) =>
		new TextEncoder().encode(JSON.stringify(value, null, 2));
	const members = (
		evidence: unknown,
		report: unknown = playwrightReport("fault-matrix"),
	) => [
		{ name: "fault-matrix.json", data: encode(evidence) },
		{ name: "fault-matrix-report.json", data: encode(report) },
	];
	const check = (
		evidence: unknown,
		producerKind: "local" | "github-actions" = "github-actions",
		report?: unknown,
	) =>
		validateClaimProof(claim, {
			commit,
			producerKind,
			members: members(evidence, report),
			root: PROJECT_ROOT,
		}).join("\n");

	const direct = (matrix: unknown) => {
		if (claim.proof.kind !== "fault-matrix")
			throw new Error("expected matrix proof");
		return faultMatrix(
			{
				commit,
				producerKind: "github-actions",
				members: members(matrix),
				root: PROJECT_ROOT,
			},
			claim.proof,
		);
	};
	const scenarioAt = (
		matrix: ReturnType<typeof faultMatrixEvidence>,
		index: number,
	) => {
		const scenario = matrix.scenarios[index];
		if (!scenario) throw new Error(`missing fixture scenario ${index}`);
		return scenario;
	};

	it("registers exactly the profiles the matrix runs", () => {
		expect(
			RELEASE_FAULT_PROFILES.map((p) => p.name),
			"independent fault inventory",
		).toEqual([
			"seeded-loss",
			"seeded-duplication",
			"seeded-reordering",
			"fixed-delay",
			"seeded-jitter",
			"burst-loss",
			"black-hole-recovery",
		]);
		expect(claim.proof.kind).toBe("fault-matrix");
		expect((claim.proof as { profiles: string[] }).profiles).toEqual(
			RELEASE_FAULT_PROFILES.map((p) => p.name),
		);
	});

	it("passes the matrix's own output plus its report from an Actions run", () => {
		expect(
			contentProblems(members(faultMatrixEvidence(commit)), claim.proof.files),
		).toEqual([]);
		expect(check(faultMatrixEvidence(commit))).toBe("");
	});

	it("is tool output: refused from --local", () => {
		expect(
			check(faultMatrixEvidence(commit), "local"),
			"outer matrix provenance",
		).toContain("fault-matrix is tool output");
	});

	it("refuses a failed, unbound or incomplete matrix", () => {
		expect(
			check({ ...faultMatrixEvidence(commit), status: "failed" }),
		).toContain("status is not passed");
		expect(check(faultMatrixEvidence("f".repeat(40)))).toContain(
			"sourceCommit is not the candidate",
		);
		const local = {
			...faultMatrixEvidence(commit),
			sourceCommit: "local-unbound",
		};
		expect(check(local)).toContain("sourceCommit is not the candidate");
		const missing = faultMatrixEvidence(commit);
		missing.scenarios.pop();
		expect(check(missing)).toContain("scenarios are not exactly");
	});

	it("refuses a profile whose fault was not injected or payload not echoed", () => {
		for (const [index, counter, fault] of [
			[0, "dropped", "loss"],
			[1, "duplicated", "duplication"],
			[2, "reordered", "reordering"],
			[3, "delayed", "delay"],
			[4, "delayed", "delay"],
			[5, "burstDropped", "burst loss"],
			[6, "blackHoled", "black hole"],
		] as const) {
			const matrix = faultMatrixEvidence(commit);
			const scenario = scenarioAt(matrix, index);
			scenario.stats[counter] = 0;
			expect(check(matrix)).toContain(
				`${scenario.profile.name}: no ${fault} injected`,
			);
		}
		const stopped = faultMatrixEvidence(commit);
		scenarioAt(stopped, 0).stats.forwarded = 0;
		expect(check(stopped)).toContain("seeded-loss: nothing was forwarded");
		const wrongPayload = faultMatrixEvidence(commit);
		(wrongPayload.scenarios[3] as { payload: string }).payload = "other";
		expect(check(wrongPayload)).toContain(
			"fixed-delay: payload did not round-trip",
		);
	});

	it("accepts reordered profile keys including nested fields", () => {
		const matrix = faultMatrixEvidence(commit);
		const burst = scenarioAt(matrix, 5);
		const { name, seed, burstLoss } = burst.profile;
		if (!burstLoss) throw new Error("missing burst fixture");
		burst.profile = {
			burstLoss: {
				packetCount: burstLoss.packetCount,
				startPacket: burstLoss.startPacket,
			},
			seed,
			name,
		};
		expect(direct(matrix)).toEqual([]);
		expect(check(matrix)).toBe("");
	});

	for (const [label, index, change] of [
		["disabled loss", 0, { lossRate: 0 }],
		["changed seed", 0, { seed: 1 }],
		["changed positive rate", 1, { duplicateRate: 0.1 }],
		["extra delay", 0, { delayMs: 1 }],
		["reordering window", 2, { reorderExtraMs: 19 }],
		["jitter window", 4, { jitterMs: 7 }],
		["burst length", 5, { burstLoss: { startPacket: 12, packetCount: 1 } }],
		["black-hole start", 6, { blackHole: { startMs: 749, durationMs: 500 } }],
	] as const) {
		it(`rejects ${label} even with a matching scenario name and positive counters`, () => {
			const matrix = faultMatrixEvidence(commit);
			const scenario = scenarioAt(matrix, index);
			Object.assign(scenario.profile, change);
			expect(contentProblems(members(matrix), claim.proof.files)).toEqual([]);
			expect(direct(matrix).join("\n")).toContain(
				"fault profile does not match",
			);
			expect(check(matrix)).toContain("fault profile does not match");
		});
	}

	for (const [label, replacement] of [
		["missing", undefined],
		["malformed", null],
		["scalar", "seeded-loss"],
		["missing injection parameters", { name: "seeded-loss", seed: 0x1a2b3c4d }],
	] as const) {
		it(`rejects ${label} profile`, () => {
			const matrix = faultMatrixEvidence(commit);
			Object.assign(scenarioAt(matrix, 0), { profile: replacement });
			expect(direct(matrix).join("\n")).toContain(
				"fault profile does not match",
			);
			expect(check(matrix), "profile rejection stage").toContain(
				replacement === undefined
					? "missing field profile"
					: typeof replacement === "object" && replacement !== null
						? "fault profile does not match"
						: "/profile: must be an object",
			);
		});
	}

	it("requires real loss even when the reported profile disables it", () => {
		const matrix = faultMatrixEvidence(commit);
		const loss = scenarioAt(matrix, 0);
		loss.profile = { ...loss.profile, lossRate: 0 };
		loss.stats.dropped = 0;
		expect(contentProblems(members(matrix), claim.proof.files)).toEqual([]);
		expect(direct(matrix)).toContain("seeded-loss: no loss injected");
		expect(check(matrix)).toContain("seeded-loss: no loss injected");
	});

	for (const count of [0, -1, 0.5, "1", Number.MAX_SAFE_INTEGER + 1]) {
		it(`rejects invalid injected and forwarded counts ${JSON.stringify(count)}`, () => {
			for (const field of ["dropped", "forwarded"]) {
				const matrix = faultMatrixEvidence(commit);
				Object.assign(scenarioAt(matrix, 0).stats, { [field]: count });
				expect(direct(matrix), "safe positive packet count").toContain(
					field === "dropped"
						? "seeded-loss: no loss injected"
						: "seeded-loss: nothing was forwarded",
				);
				expect(check(matrix), "counter rejection stage").toContain(
					!Number.isSafeInteger(count)
						? `/stats/${field}: must be an integer`
						: field === "dropped"
							? "seeded-loss: no loss injected"
							: "seeded-loss: nothing was forwarded",
				);
			}
		});
	}

	it("R5E15 burst counts must be attainable under a directional packet split", () => {
		const matrix = faultMatrixEvidence(commit);
		const stats = scenarioAt(matrix, 5).stats;
		const trial = (seen: number, dropped: number) => {
			Object.assign(stats, {
				seen,
				dropped,
				burstDropped: dropped,
				forwarded: seen - dropped,
			});
			return check(matrix);
		};
		expect(trial(196, 6)).toBe("");
		expect(trial(196, 3)).toBe("");
		expect(
			trial(196, 2),
			"burst loss cannot undercount both directions",
		).toContain("burst-loss: inconsistent packet accounting");
		expect(
			trial(11, 1),
			"burst loss cannot precede its start packet",
		).toContain("burst-loss: inconsistent packet accounting");
		expect(trial(20, 4)).toContain(
			"burst-loss: inconsistent packet accounting",
		);
	});

	it("R5E16 fault proof requires complete consistent evidence over the actual outage", () => {
		const matrix = faultMatrixEvidence(commit);
		expect(check(matrix)).toBe("");
		expect(
			check({ ...matrix, error: "cleanup failed" }),
			"failure cannot accompany passed fault evidence",
		).toContain("passed fault matrix records an error");
		expect(check({ ...matrix, schemaVersion: 2 })).toContain(
			"unexpected fault matrix schema",
		);
		expect(
			check({ ...matrix, finishedAt: undefined }),
			"fault evidence must finish",
		).toContain("valid completion interval");
		expect(check({ ...matrix, finishedAt: matrix.startedAt })).toContain(
			"valid completion interval",
		);
		expect(
			check({ ...matrix, finishedAt: "2026-10-30T09:59:59.999Z" }),
		).toContain("valid completion interval");
		expect(
			check({ ...matrix, finishedAt: "2026-10-30T10:00:15.000Z" }),
			"fault scenarios cannot overlap",
		).toContain("scenarios exceed the reported interval");
		expect(direct({ ...matrix, startedAt: "2026" })).toContain(
			"fault matrix missing a valid completion interval",
		);
		expect(direct({ ...matrix, finishedAt: [matrix.finishedAt] })).toContain(
			"fault matrix missing a valid completion interval",
		);
		const outage = scenarioAt(matrix, 6);
		outage.durationMs = 0;
		expect(check(matrix)).toContain("invalid scenario duration");
		outage.durationMs = -10;
		expect(check(matrix)).toContain("invalid scenario duration");
		outage.durationMs = 1579.5;
		expect(check(matrix)).toContain("invalid scenario duration");
		outage.durationMs = 1249;
		expect(
			check(matrix),
			"outage must complete before successful recovery",
		).toContain("scenario stopped before black-hole recovery");
	});

	it("R5E8 fault proof conserves packets and binds the fault project", () => {
		const matrix = faultMatrixEvidence(commit);
		expect(check(matrix)).toBe("");
		expect(check(matrix, "github-actions", playwrightReport())).toContain(
			"incorrect browser or server configuration",
		);
		const stats = scenarioAt(matrix, 0).stats;
		stats.forwarded++;
		expect(check(matrix), "fault proof requires packet conservation").toContain(
			"inconsistent packet accounting",
		);
		stats.forwarded--;
		stats.seen = 0;
		expect(check(matrix)).toContain("inconsistent packet accounting");
		stats.seen = 120;
		stats.delayed = 5;
		expect(check(matrix)).toContain("inconsistent packet accounting");
	});
	it("refuses a failing report and unknown fields", () => {
		const report = {
			...playwrightReport("fault-matrix"),
			stats: {
				...playwrightReport("fault-matrix").stats,
				expected: 0,
				unexpected: 1,
			},
		};
		const problems = check(
			faultMatrixEvidence(commit),
			"github-actions",
			report,
		);
		expect(problems, "expected report floor").toContain(
			"report: fault-matrix-report.json: stats.expected must be at least 1",
		);
		expect(problems, "unexpected result rejection").toContain(
			"report: fault-matrix-report.json: stats.unexpected is not 0",
		);
		expect(problems, "report execution reconciliation").toContain(
			"Playwright totals disagree with executions",
		);
		const extra = { ...faultMatrixEvidence(commit), env: { HOME: "/x" } };
		expect(check(extra)).toContain("unknown field");
	});
});

describe("native command proof", () => {
	const commit = "0123456789abcdef0123456789abcdef01234567";
	const gates = nativeGates(commit);
	const claim = committedClaim("native-local-gates");
	const expected = gates["commands/bun-test-Linux.json"].command;
	const check = (command: string[]) => {
		const members = Object.entries({
			...gates,
			"commands/bun-test-Linux.json": {
				...gates["commands/bun-test-Linux.json"],
				command,
			},
		}).map(([name, value]) => ({
			name,
			data: new TextEncoder().encode(JSON.stringify(value)),
		}));
		return validateClaimProof(claim, {
			commit,
			producerKind: "github-actions",
			members,
			root: PROJECT_ROOT,
		});
	};

	it("R5E9 native gates require both Linux commands from the selected producer", () => {
		const checkLane = (
			record: ReturnType<typeof commandRecord>,
			extra = false,
		) => {
			const docs: Record<string, unknown> = {
				"commands/bun-test-Linux.json": record,
				"commands/cargo-test-Linux.json":
					gates["commands/cargo-test-Linux.json"],
			};
			if (extra)
				docs["commands/extra.json"] = commandRecord(commit, "extra", [
					"echo",
					"unused",
				]);
			return validateClaimProof(claim, {
				commit,
				producerKind: "github-actions",
				root: PROJECT_ROOT,
				members: Object.entries(docs).map(([name, value]) => ({
					name,
					data: new TextEncoder().encode(JSON.stringify(value)),
				})),
			}).join("\n");
		};
		const bun = gates["commands/bun-test-Linux.json"];
		expect(checkLane(bun)).toBe("");
		expect(
			checkLane({ ...bun, platform: { ...bun.platform, os: "darwin" } }),
			"native producer must be Linux",
		).toContain("missing exact command lane bun-test-Linux");
		expect(
			checkLane({ ...bun, name: "bun-test-macOS" }),
			"native record cannot change lanes",
		).toContain("missing exact command lane bun-test-Linux");
		expect(
			checkLane(bun, true),
			"native pair cannot include unrelated records",
		).toContain("expected exactly 2 command lanes");
	});
	it("requires the actual argv and refuses narrower suites and other executables", () => {
		expect(check(expected)).toEqual([]);
		for (const command of [
			[expected.join(" ")],
			["echo", ...expected],
			["bun", "test", "packages"],
			expected.slice(0, -2),
			[...expected.slice(0, -1), "**/test/**"],
			[...expected, "--ignore", "**/native/**"],
		])
			expect(check(command).join("\n")).toContain("no command record runs");
	});

	it("publishes the precise exclusion glob and still rejects host paths inside arguments", () => {
		const scrubArgv = (command: string[]) =>
			scrubFile(
				"commands/bun-test-Linux.json",
				new TextEncoder().encode(
					JSON.stringify({ ...gates["commands/bun-test-Linux.json"], command }),
				),
				{ repoRoots: [], redactHostPaths: false, forbiddenLiterals: [] },
			);
		const result = scrubArgv(expected);
		expect(result.ok).toBe(true);
		if (!result.ok) throw new Error(result.problems.join("\n"));
		expect(JSON.parse(new TextDecoder().decode(result.data)).command).toEqual(
			expected,
		);
		for (const extra of [
			"/tmp/checkout",
			"**/test/wasm/**/home/runner",
			"prefix=**/test/wasm/**/srv/runner",
		]) {
			expect(scrubArgv([...expected, extra]).ok).toBe(false);
		}
	});
});

describe("supply-chain-provenance proof", () => {
	const commit = "0123456789abcdef0123456789abcdef01234567";
	const claim = committedClaim("supply-chain-provenance");
	const install = commandRecord(commit, "npm-install-published", [
		"npm",
		"install",
		"--ignore-scripts",
		"--save-exact",
		"@webtransport-bun/webtransport@1.0.0-rc.1",
	]);
	const audit = commandRecord(commit, "npm-audit-signatures", [
		"npm",
		"audit",
		"signatures",
	]);
	install.platform.os = "linux";
	audit.platform.os = "linux";
	const summary = (count: number) => ({
		schemaVersion: 1,
		kind: "summary",
		commit,
		generatedAt: "2026-10-30T10:06:00.000Z",
		recordCount: count,
		records: [install, audit].slice(-count).map(({ name, artifactSha256 }) => ({
			name,
			path: `commands/${name}.json`,
			artifactSha256,
		})),
	});
	const encode = (value: unknown) =>
		new TextEncoder().encode(JSON.stringify(value, null, 2));
	const check = (
		files: Record<string, unknown>,
		producerKind: "local" | "github-actions" = "github-actions",
	) => {
		const members = Object.entries(files).map(([name, value]) => ({
			name,
			data: encode(value),
		}));
		return [
			...contentProblems(members, claim.proof.files),
			...validateClaimProof(claim, {
				commit,
				tag: "v1.0.0-rc.1",
				producerKind,
				members,
				root: PROJECT_ROOT,
			}),
		].join("\n");
	};

	it("passes the recorded install of the published version plus the audit", () => {
		expect(
			check({
				"commands/npm-install-published.json": install,
				"commands/npm-audit-signatures.json": audit,
				"summary.json": summary(2),
			}),
		).toBe("");
	});

	it("refuses an audit without the install of the published package", () => {
		expect(
			check({
				"commands/npm-audit-signatures.json": audit,
				"summary.json": summary(1),
			}),
		).toContain("@webtransport-bun/webtransport@");
	});

	it("refuses a failed audit and a local record", () => {
		expect(
			check({
				"commands/npm-install-published.json": install,
				"commands/npm-audit-signatures.json": { ...audit, exitCode: 1 },
				"summary.json": summary(2),
			}),
		).toContain("exitCode 1");
		expect(
			check(
				{
					"commands/npm-install-published.json": install,
					"commands/npm-audit-signatures.json": audit,
					"summary.json": summary(2),
				},
				"local",
			),
		).toContain("GitHub Actions run");
	});
});

function soakFixture(commit: string) {
	return {
		mode: "aggregate",
		status: "pass",
		segmentCount: 1,
		expectedSegmentCount: 1,
		candidateCommit: commit,
		seed: "campaign-2026-10-30",
		continuityTokenDigest: "b".repeat(64),
		source: { head: commit, dirty: false },
		workflowSource: { ref: "refs/tags/v1.0.0-rc.2", sha: commit },
		runnerType: "self-hosted",
		runnerMode: "dedicated",
		runnerProfile: "large",
		rates: { sessions: 500, datagramsPerSec: 500, streamsPerSec: 5 },
		thresholds: {
			maxSessionErrors: 0,
			maxDatagramErrors: 0,
			maxStreamErrors: 0,
			rssTrendMaxRel: 0.1,
			rssTrendMinAbsMb: 32,
			rssCeilMb: 1750,
			maxGapMs: 60000,
		},
		debugKnobs: {
			heapDebug: false,
			heapDebugIntervalMs: 0,
			committedAbortMb: 2200,
		},
		h7Delivery: {
			datagramBatchRequested: 64,
			datagramBatchResolved: 64,
			payloadDeliveryRequested: "default",
			payloadDeliveryResolved: "default",
			diagnosticsEnabled: false,
		},
		datagramsSent: 1000,
		datagramsReceived: 1000,
		deliveryRatio: 1,
		toolchain: {
			bun: "1.3.14",
			rustc: "rustc 1.100.1 (a1b2c3d4e 2026-07-01)",
			cc: {
				path: "/usr/bin/cc",
				version: "cc (Ubuntu 13.2.0) 13.2.0",
				versionSha256: createHash("sha256")
					.update("cc (Ubuntu 13.2.0) 13.2.0")
					.digest("hex"),
			},
			cxx: {
				path: "/usr/bin/c++",
				version: "c++ (Ubuntu 13.2.0) 13.2.0",
				versionSha256: createHash("sha256")
					.update("c++ (Ubuntu 13.2.0) 13.2.0")
					.digest("hex"),
			},
		},
		segments: [
			{
				index: 1,
				file: "soak-segment-01-of-01.json",
				finalStateHash: "c".repeat(64),
				startedAtMs: 1,
				endedAtMs: 86400001,
				status: "pass",
			},
		],
		totalDurationSeconds: 86400,
		aggregateHash: "d".repeat(64),
	};
}

describe("soak claim proof", () => {
	const commit = "0123456789abcdef0123456789abcdef01234567";
	function check(
		input: ReturnType<typeof soakFixture>,
		hours = 24,
		reseal = true,
	) {
		const { aggregateHash, ...payload } = input;
		const canonical = (value: unknown): unknown => {
			if (Array.isArray(value)) return value.map(canonical);
			if (value && typeof value === "object")
				return Object.fromEntries(
					Object.entries(value)
						.sort(([a], [b]) => a.localeCompare(b))
						.map(([key, v]) => [key, canonical(v)]),
				);
			return value;
		};
		const doc = {
			...payload,
			aggregateHash: reseal
				? createHash("sha256")
						.update(JSON.stringify(canonical(payload)))
						.digest("hex")
				: aggregateHash,
		};
		return validateClaimProof(committedClaim(`soak-${hours}h`), {
			producerKind: "github-actions",
			root: PROJECT_ROOT,
			commit,
			members: [
				{
					name: `soak/soak-aggregate-${hours}h.json`,
					data: new TextEncoder().encode(JSON.stringify(doc)),
				},
			],
		});
	}
	it("R5E24 checks sealed campaign source, configured time, elapsed time and counters", () => {
		const doc = soakFixture(commit);
		expect(check(doc)).toEqual([]);
		expect(check(doc, 24, false)).toEqual(["aggregate hash mismatch"]);
		expect(
			check({ ...doc, source: { head: "b".repeat(40), dirty: false } }),
		).toEqual(["aggregate source head differs from candidate"]);
		expect(check({ ...doc, totalDurationSeconds: 86399 })).toEqual([
			"aggregate configured duration differs from claim",
		]);
		expect(check({ ...doc, datagramsReceived: 1001 })).toEqual([
			"invalid aggregate datagram count",
		]);
		expect(check({ ...doc, deliveryRatio: 0.5 })).toEqual([
			"aggregate delivery ratio differs from counters",
		]);
		const one = doc.segments[0];
		if (!one) throw new Error("missing fixture segment");
		expect(check({ ...doc, segments: [{ ...one, index: 19 }] })).toEqual([
			"aggregate segment position or filename differs",
		]);
		expect(
			check({
				...doc,
				segments: [{ ...one, file: "soak-segment-02-of-01.json" }],
			}),
		).toEqual(["aggregate segment position or filename differs"]);
		expect(
			check({ ...doc, segments: [{ ...one, endedAtMs: 1 + 86400000 }] }),
		).toEqual([]);
		expect(
			check({ ...doc, segments: [{ ...one, endedAtMs: 1 + 86399999 }] }),
		).toEqual(["insufficient measured segment duration"]);
		expect(
			check({ ...doc, segments: [{ ...one, startedAtMs: 2, endedAtMs: 1 }] }),
		).toEqual(["insufficient measured segment duration"]);
		expect(check({ ...doc, runnerType: "unknown" })).toContain(
			"unexpected soak runner or campaign geometry",
		);
		expect(
			check({ ...doc, thresholds: { ...doc.thresholds, maxGapMs: 300001 } }),
		).toEqual(["invalid campaign gap policy"]);
	});
	it("R5E24 checks hosted 24h and 72h gap and overlap independently", () => {
		for (const hours of [24, 72]) {
			const doc = soakFixture(commit);
			const one = doc.segments[0];
			if (!one) throw new Error("missing segment");
			const count = hours === 24 ? 5 : 15;
			const hosted = (gap: number) => ({
				...doc,
				runnerType: "github-hosted",
				segmentCount: count,
				expectedSegmentCount: count,
				totalDurationSeconds: hours * 3600,
				segments: Array.from({ length: count }, (_, i) => ({
					...one,
					index: i + 1,
					file: `soak-segment-${String(i + 1).padStart(2, "0")}-of-${String(count).padStart(2, "0")}.json`,
					startedAtMs: 1 + i * (17280000 + gap),
					endedAtMs: 17280001 + i * (17280000 + gap),
				})),
			});
			expect(check(hosted(60000), hours)).toEqual([]);
			expect(check(hosted(-5000), hours)).toEqual([]);
			expect(check(hosted(60001), hours)).toContain(
				"aggregate segment gap or overlap exceeds policy",
			);
			expect(check(hosted(-5001), hours)).toContain(
				"aggregate segment gap or overlap exceeds policy",
			);
		}
	});
});

// ---- content allowlist -----------------------------------------------------

describe("evidence content allowlist", () => {
	const commit = "0123456789abcdef0123456789abcdef01234567";
	const realRegistry = JSON.parse(
		readFileSync(join(PROJECT_ROOT, "docs", "release-claims.json"), "utf8"),
	) as { claims: RegisteredClaim[] };
	const filesFor = (claimId: string) => {
		const claim = realRegistry.claims.find((c) => c.id === claimId);
		if (!claim) throw new Error(claimId);
		return claim.proof.files;
	};
	const member = (name: string, value: unknown) => ({
		name,
		data: new TextEncoder().encode(
			typeof value === "string" ? value : JSON.stringify(value, null, 2),
		),
	});
	const secret = Buffer.from("LOKALISE_API_TOKEN=supersecretvalue").toString(
		"base64",
	);
	const chunked = (separator: string) =>
		(secret.match(/.{1,4}/g) ?? []).join(separator);

	// Single, doubled, mixed and long separators, line breaks and natural
	// word gaps: a permissive decoder skips them all.
	for (const separator of [
		"!",
		".",
		",",
		":",
		" ",
		"!!",
		"!.,:",
		".,!:;",
		"!@#$%^&*()",
		"          ",
		"\n",
		", ",
		"! ",
	]) {
		it(`refuses base64 split by ${JSON.stringify(separator)} in a free-text field`, () => {
			const gates = nativeGates(commit);
			const record = {
				...gates["commands/cargo-test-Linux.json"],
				command: ["cargo", "test", chunked(separator)],
			};
			const problems = contentProblems(
				[member("ci/commands/cargo-test-Linux.json", record)],
				filesFor("native-local-gates"),
			);
			// (a line break in a one-line field is refused outright)
			expect(problems.join("\n")).toMatch(/opaque run|encoded|non-printable/);
			const diagnostic = problems.join("\n");
			expect(diagnostic, "no split argument disclosure").not.toContain(
				chunked(separator),
			);
			// A prefix-only check misses a leaked middle or final quartet.
			const encoded = secret.match(/.{4}/g) ?? [];
			expect(encoded.join("")).toBe(secret);
			for (const [index, chunk] of encoded.entries())
				expect(
					diagnostic,
					"no encoded chunk disclosure at " + index,
				).not.toContain(chunk);
			expect(diagnostic, "no decoded disclosure").not.toMatch(
				/LOKALISE|supersecretvalue/,
			);
		});
		it(`the scanner also rejoins base64 split by ${JSON.stringify(separator)}`, () => {
			const result = scrubFile(
				"proof.json",
				new TextEncoder().encode(JSON.stringify({ note: chunked(separator) })),
				{ repoRoots: [], redactHostPaths: false, forbiddenLiterals: [] },
			);
			expect(result.ok).toBe(false);
		});
	}

	it("refuses the review-note payload from round 4 and its variants", () => {
		const review = (notes: string) =>
			contentProblems(
				[
					member("review.json", {
						schemaVersion: 1,
						kind: "review",
						commit,
						reviewer: "release reviewer",
						scope: "full candidate",
						verdict: "pass",
						findings: { P0: 0, P1: 0, P2: 0, P3: 0, P4: 0 },
						notes,
					}),
				],
				filesFor("auto-review-zero-p0-p4"),
			).join("\n");
		// Separators of every width between chunks of every width.
		for (const width of [1, 2, 3, 4, 6, 8])
			for (const separator of ["!!", "!.,:", " ~ ", "\n\n", "  ", "!", ", "]) {
				const chunks = secret.match(new RegExp(`.{1,${width}}`, "g")) ?? [];
				expect(
					review(chunks.join(separator)),
					`${width} ${JSON.stringify(separator)}`,
				).toMatch(/opaque run|encoded|non-printable/);
			}
		// Raw (non-printable) key material, split up: refused by churn.
		const raw = Buffer.from(
			Array.from({ length: 33 }, (_, i) => (i * 97 + 13) % 256),
		).toString("base64");
		for (const separator of ["!!", "!.,:", "\n"])
			expect(review((raw.match(/.{1,4}/g) ?? []).join(separator))).toMatch(
				/opaque run|encoded|non-printable/,
			);
		// A multi-line log split one chunk per line is one run to a decoder.
		for (const separator of ["\n", "\n\n", "\r\n!!\r\n"])
			expect(
				opaqueRunReason((secret.match(/.{1,4}/g) ?? []).join(separator)),
			).toBeTruthy();
		// Natural notes stay accepted.
		expect(
			review(
				"Reviewed the full candidate: no findings. Checked P0..P4 queues, the 0-RTT path, x86_64 and arm64 builds, and the 2026-10-30 CI runs.",
			),
		).toBe("");
	});

	it("keeps accepting natural log lines with counters, units and addresses", () => {
		for (const line of [
			"INFO: Loaded 1 modules   (12345 inline 8-bit counters): 12345 [0x55d5c8a0b2c0, 0x55d5c8a0e2f1),",
			"#65536\tpulse  cov: 1301 ft: 2511 corp: 40/3Kb lim: 4096 exec/s: 21845 rss: 64Mb",
			"test result: ok. 442 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.35s",
			"(pass) native 0-RTT > a plain (non-resumed) connect never offers early data even with enable0Rtt [55.02ms]",
			"     Running `target/x86_64-unknown-linux-gnu/release/h3_frame -max_total_time=60 -timeout=10`",
			"seen 205 forwarded 189 dropped 16 duplicated 0 delayed 0 reordered 0",
		])
			expect(opaqueRunReason(line), line).toBeUndefined();
	});

	it("projects native, WASM and fault reporter configuration before release scanning", () => {
		const report = playwrightReport();
		const metadata = {
			actualWorkers: 1,
			ci: {
				commitHash: commit,
				buildHref: "https://github.com/x/y/actions/runs/1",
			},
			gitCommit: {
				author: {
					name: "Someone",
					email: "someone@example.invalid",
					time: 1,
				},
			},
		};
		const raw = {
			...report,
			config: {
				...report.config,
				metadata,
				argv: [
					"/opt/runner/playwright",
					"test",
					"--grep",
					"private case selection",
				],
				failOnFlakyTests: false,
				filteredProjects: [
					{
						metadata,
						use: { launchOptions: { args: ["--profile=personal"] } },
					},
				],
				projects: report.config.projects.map((project) => ({
					...project,
					metadata,
					extraConfig: "private project option",
				})),
			},
		};
		const expected = structuredClone(report);
		const clean = sanitizeReport(raw);
		expect(clean).toEqual(expected);
		for (const [claim, name] of [
			["chromium-native-interop", "interop-evidence.json"],
			["chromium-wasm-interop", "interop-evidence-wasm.json"],
			["fault-matrix", "fault-matrix-report.json"],
		] as const) {
			expect(
				contentProblems([member(name, raw)], filesFor(claim)).join("\n"),
			).toContain("unknown field");
			expect(contentProblems([member(name, clean)], filesFor(claim))).toEqual(
				[],
			);
		}
	});

	it("accepts Playwright's serialized webServer.wait and nothing inside it", () => {
		// playwright.config.ts waits on a stdout RegExp, which the JSON reporter
		// serializes as {}. The v1.0.0-rc.4 release scan refused that report.
		const report = playwrightReport() as {
			config: { webServer: Record<string, unknown> };
		};
		report.config.webServer.wait = { stdout: {} };
		expect(
			contentProblems(
				[member("r/interop.json", report)],
				filesFor("chromium-native-interop"),
			),
		).toEqual([]);
		report.config.webServer.wait = { stdout: { source: "secret" } };
		expect(
			contentProblems(
				[member("r/interop.json", report)],
				filesFor("chromium-native-interop"),
			).join("\n"),
		).toContain("unknown field");
		report.config.webServer.wait = { timeout: 5 };
		expect(
			contentProblems(
				[member("r/interop.json", report)],
				filesFor("chromium-native-interop"),
			).join("\n"),
		).toContain("unknown field");
		// Inherited Object.prototype names are not declared fields either.
		for (const raw of [
			'{"constructor":{"source":"secret"}}',
			'{"toString":"secret"}',
			'{"__proto__":{"source":"secret"}}',
		]) {
			report.config.webServer.wait = { stdout: JSON.parse(raw) };
			expect(
				contentProblems(
					[member("r/interop.json", report)],
					filesFor("chromium-native-interop"),
				).join("\n"),
			).toContain("unknown field");
		}
	});

	it("refuses an unknown extra field, recursively", () => {
		const evidence = { ...iwaEvidence(commit), extra: "harmless" };
		expect(
			contentProblems(
				[member("iwa/evidence.json", evidence)],
				filesFor("iwa-direct-sockets"),
			).join("\n"),
		).toContain("unknown field");
		const nested = iwaEvidence(commit);
		(nested.functional as Record<string, unknown>).note = "x";
		expect(
			contentProblems(
				[member("iwa/evidence.json", nested)],
				filesFor("iwa-direct-sockets"),
			).join("\n"),
		).toContain("unknown field");
	});

	it("refuses files a proof kind does not declare, and logs outside their grammar", () => {
		expect(
			contentProblems(
				[
					member("iwa/evidence.json", iwaEvidence(commit)),
					member("iwa/origin.txt", "isolated-app://x\n"),
				],
				filesFor("iwa-direct-sockets"),
			).join("\n"),
		).toContain("not a file this proof kind may contain");
		expect(
			contentProblems(
				[
					member(
						"coverage/bun/lcov.info",
						`SF:src/a.ts\nDA:1,1\nNOTE:${chunked("")}\nend_of_record\n`,
					),
				],
				[{ match: "lcov.info", schema: "lcov" }],
			).join("\n"),
		).toContain("outside the lcov grammar");
	});

	it("refuses a digest-shaped value outside a declared digest field", () => {
		const review = {
			schemaVersion: 1,
			kind: "review",
			commit,
			reviewer: "codex",
			scope: `release ${"a1b2c3d4".repeat(4)}`,
			verdict: "pass",
			findings: { P0: 0, P1: 0, P2: 0, P3: 0, P4: 0 },
		};
		expect(
			contentProblems(
				[member("review.json", review)],
				filesFor("auto-review-zero-p0-p4"),
			).join("\n"),
		).toContain("opaque run");
	});

	it("accepts representative tool output under each claim’s content schema", () => {
		const smoke = fuzzSmoke();
		// Previously published reports can contain the complete tool log.
		const h3 = smoke.commandResults.find((result) =>
			result.command.includes("h3_frames"),
		);
		if (!h3) throw new Error("H3 fixture command is missing");
		h3.stderr = [
			"   Compiling ring v0.17.8",
			"    Finished `release` profile [optimized + debuginfo] target(s) in 1m 02s",
			"     Running `target/x86_64-unknown-linux-gnu/release/h3_frames -max_total_time=30 -timeout=10`",
			"INFO: Running with entropic power schedule (0xFF, 100).",
			"INFO: Seed: 3141592653",
			"INFO: Loaded 1 modules   (12345 inline 8-bit counters): 12345 [0x55d5c8a0b2c0, 0x55d5c8a0e2f1),",
			"#2\tINITED cov: 1234 ft: 2345 corp: 12/1024b exec/s: 0 rss: 31Mb",
			"#65536\tpulse  cov: 1301 ft: 2511 corp: 40/3Kb lim: 4096 exec/s: 21845 rss: 64Mb",
			h3.stderr,
		].join("\n");
		h3.stderrBytes = Buffer.byteLength(h3.stderr);
		const cases: [string, { name: string; data: Uint8Array }[]][] = [
			[
				"native-local-gates",
				Object.entries(nativeGates(commit)).map(([name, value]) =>
					member(`release-evidence-native-gates/${name}`, value),
				),
			],
			[
				"chromium-native-interop",
				[member("interop-evidence/interop-evidence.json", playwrightReport())],
			],
			["fuzz-gates", [member("fuzz/release-smoke.json", smoke)]],
			[
				"coverage-gates",
				[
					member("coverage-artifacts/native-coverage.json", {
						data: [
							{
								files: [
									{
										filename: "<repo>/crates/native/src/limits.rs",
										segments: [[1, 1, 5, true, true, false]],
										branches: [[3, 5, 3, 20, 1, 0, 0, 0, 4]],
										expansions: [],
										summary: {
											lines: { count: 10, covered: 9, percent: 90 },
											functions: { count: 2, covered: 2, percent: 100 },
											regions: {
												count: 4,
												covered: 4,
												notcovered: 0,
												percent: 100,
											},
											branches: {
												count: 2,
												covered: 2,
												notcovered: 0,
												percent: 100,
											},
										},
									},
								],
								functions: [
									{
										name: "_RNvMs0_NtCsiQbL8HVQ6bn_6native6limitsNtB5_6Limits3new",
										count: 5,
										regions: [[1, 1, 3, 2, 5, 0, 0, 0]],
										branches: [],
										filenames: ["<repo>/crates/native/src/limits.rs"],
									},
								],
								totals: {
									lines: { count: 10, covered: 9, percent: 90 },
									functions: { count: 2, covered: 2, percent: 100 },
								},
							},
						],
						type: "llvm.coverage.json.export",
						version: "2.0.1",
					}),
					member(
						"coverage-artifacts/bun/lcov.info",
						"TN:\nSF:packages/webtransport/src/backend.ts\nFN:12,createBackend\nFNDA:3,createBackend\nFNF:1\nFNH:1\nDA:12,3\nDA:13,3\nLF:2\nLH:2\nend_of_record\n",
					),
				],
			],
			[
				"package-artifact",
				[
					member("npm-publish-input-1/candidate-identity.json", {
						schemaVersion: 1,
						repository: REPO,
						workflowPath: ".github/workflows/release.yml",
						releaseRunId: 5,
						releaseRunAttempt: 1,
						candidateCommit: commit,
						tag: "v1.0.0-rc.2",
						packageVersion: "1.0.0-rc.2",
						tarball: "webtransport-bun-webtransport-1.0.0-rc.2.tgz",
						tarballSha256: "a".repeat(64),
					}),
				],
			],
			[
				"soak-24h",
				[
					member(
						"soak/soak-aggregate-0123456789ab-5x.json",
						soakFixture(commit),
					),
				],
			],
			[
				"iwa-direct-sockets",
				Object.entries(iwaEvidencePair(commit)).map(([name, record]) =>
					member(`iwa/${name}`, record),
				),
			],
			[
				"auto-review-zero-p0-p4",
				[
					member("review/review.json", {
						schemaVersion: 1,
						kind: "review",
						commit,
						reviewer: "codex architect + critic",
						scope: "full repository at the candidate",
						verdict: "pass",
						findings: { P0: 0, P1: 0, P2: 0, P3: 0, P4: 0 },
					}),
				],
			],
			[
				"final-no-change-confirmation",
				[
					member("freeze/no-change.json", {
						schemaVersion: 1,
						kind: "no-change-confirmation",
						commit,
						frozenAt: "2026-10-30T00:00:00.000Z",
						verdict: "pass",
						changedFilesSinceFreeze: [],
					}),
				],
			],
		];
		for (const [claimId, members] of cases)
			expect(contentProblems(members, filesFor(claimId)), claimId).toEqual([]);
	});
});
