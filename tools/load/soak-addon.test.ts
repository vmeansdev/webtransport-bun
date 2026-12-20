import { afterEach, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	type RegisteredClaim,
	validateClaimProof,
} from "../../scripts/release-claims.ts";

import {
	aggregateSegments,
	bunVersionAtLeast,
	computeSegmentObservedOperationCounts,
	countLsof,
	countProcSockets,
	evaluateTrendAndRecovery,
	finalizeSoakSegment,
	type H7HostedExpectations,
	loadProportionalRssCeilMb,
	resolveRssCeilMb,
	type Sample,
	verifyH7Hosted,
} from "./soak-addon.ts";

const ROOT = join(import.meta.dir, "..", "..");
const HARNESS = join(import.meta.dir, "soak-addon.ts");
const WORKFLOW = join(ROOT, ".github", "workflows", "soak-long.yml");
const VALIDATOR = join(ROOT, "scripts", "validate-soak-inputs.sh");
const tempRoots: string[] = [];

type SegmentArtifact = Parameters<typeof aggregateSegments>[0][number];

afterEach(() => {
	for (const root of tempRoots.splice(0)) {
		rmSync(root, { force: true, recursive: true });
	}
});

function canonicalize(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(canonicalize);
	if (value && typeof value === "object") {
		return Object.fromEntries(
			Object.entries(value as Record<string, unknown>)
				.sort(([left], [right]) => left.localeCompare(right))
				.map(([key, nested]) => [key, canonicalize(nested)]),
		);
	}
	return value;
}

function sha256Hex(value: unknown): string {
	return createHash("sha256")
		.update(JSON.stringify(canonicalize(value)))
		.digest("hex");
}

function seal(segment: SegmentArtifact): SegmentArtifact {
	segment.initialStateHash = sha256Hex({
		baselineMetrics: {
			...segment.baselineMetrics,
			peakSessions: 0,
			peakStreams: 0,
		},
	});
	segment.finalStateHash = sha256Hex({
		finalMetrics: segment.finalMetrics,
		mainLoad: segment.mainLoad,
		phases: segment.phaseRecords,
		trend: segment.trend,
	});
	return resealEnvelope(segment);
}

function resealEnvelope(segment: SegmentArtifact): SegmentArtifact {
	segment.segmentHash = sha256Hex({ ...segment, segmentHash: undefined });
	return segment;
}

type ChildLoad = SegmentArtifact["mainLoad"];

// Independent wire fixture matching the reference binary's fixed stdout rows.
// Recompute only when intentionally changing the underlying operation totals.
function recordChild(
	load: ChildLoad,
	edits: Partial<NonNullable<ChildLoad["accounting"]>> = {},
) {
	const mode = load.observedReconnects ? "reconnect" : "load";
	const sessions = load.sessionsOk + load.sessionsErr;
	const a = {
		sessions,
		suites: load.sessionsOk,
		probeSends: load.sessionsOk,
		refusedStreams: 0,
		datagramAttempts: load.datagramsSent + load.datagramsErr,
		datagramSuccesses: load.datagramsSent,
		datagramFailures: load.datagramsErr,
		streamAttempts: load.streamsOpened + load.streamsErr,
		streamSuccesses: load.streamsOpened,
		streamFailures: load.streamsErr,
		loadStreams: load.streamsOpened - 4 * load.sessionsOk,
		...edits,
	};
	load.accounting = a;
	const rx = load.datagramsReceived * 16;
	const summary = {
		mode,
		requiredOperationClasses: load.requiredOperationClasses,
		observedOperationCounts: load.observedOperationCounts,
		observedReconnects: load.observedReconnects,
		datagramsReceived: load.datagramsReceived,
		datagramBytesSent: 0,
		datagramBytesReceived: rx,
	};
	load.stdout =
		[
			"load-client: arrival=uniform tick_hz=64 latency_stamp=false",
			load.stdout.split(/\r?\n/)[1] ?? "",
			"load-client: summary " + JSON.stringify(summary),
			`load-client: sessions ok=${load.sessionsOk} err=${load.sessionsErr}`,
			"load-client: skipped ticks=0",
			"load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0",
			`load-client: datagrams sent=${load.datagramsSent} err=${load.datagramsErr}`,
			`load-client: datagrams received=${load.datagramsReceived} bytes tx=0 rx=${rx}`,
			`load-client: streams opened=${load.streamsOpened} err=${load.streamsErr}`,
			`load-client: load streams opened=${a.loadStreams}`,
			`load-client: accounting sessions=${a.sessions} suites=${a.suites} probeSends=${a.probeSends} refusedStreams=${a.refusedStreams} datagrams=${a.datagramAttempts}/${a.datagramSuccesses}/${a.datagramFailures} streams=${a.streamAttempts}/${a.streamSuccesses}/${a.streamFailures}`,
			"load-client: PASS",
		].join("\n") + "\n";
	return load;
}

function segment(
	index: number,
	overrides: Partial<SegmentArtifact> = {},
): SegmentArtifact {
	const startedAtMs =
		overrides.startedAtMs ?? (index === 1 ? 1000 : 21_601_500);
	const durationSeconds = overrides.durationSeconds ?? 21600;
	const plannedEnd = startedAtMs + durationSeconds * 1000;
	return withPhaseEvidence({
		version: 1,
		status: "pass",
		mode: "segment",
		repoRoot: "/stable/logical/repo",
		segmentIndex: index,
		segmentCount: 2,
		candidateCommit: "a".repeat(40),
		actualCommit: "a".repeat(40),
		candidateRef: "refs/tags/v1.0.0",
		seed: "campaign-seed",
		continuityTokenDigest: "b".repeat(64),
		previousFinalHash: index === 1 ? null : segment(1).finalStateHash,
		startedAtMs,
		endedAtMs: plannedEnd,
		durationSeconds,
		runnerType: "github-hosted",
		runnerMode: "dedicated",
		runnerProfile: "large",
		source: { head: "a".repeat(40), dirty: false },
		workflowSource: { ref: null, sha: null },
		h7Delivery: {
			datagramBatchRequested: "64",
			datagramBatchResolved: 64,
			payloadDeliveryRequested: null,
			payloadDeliveryResolved: "arraybuffer",
			diagnosticsEnabled: false,
			diagnostics: null,
			datagramsSent: 1000,
			datagramsReceived: 800,
			deliveryRatio: 0.8,
		},
		toolchain: {
			bun: "1.5.0",
			rustc: "rustc 1.100.1",
			cc: { path: "/usr/bin/clang", version: "clang version 18.1.8" },
			cxx: { path: "/usr/bin/clang++", version: "clang version 18.1.8" },
		},
		rates: { sessions: 100, datagramsPerSec: 100, streamsPerSec: 5 },
		requiredOperationClasses: [
			"datagram-echo",
			"uni-echo",
			"bidi-echo",
			"stream-reset",
			"stop-sending",
			"idle-peers",
			"overload",
			"reconnect-churn",
			"cert-rotation",
		],
		observedOperationCounts: {
			"datagram-echo": 100,
			"uni-echo": 100,
			"bidi-echo": 100,
			"stream-reset": 100,
			"stop-sending": 100,
			"idle-peers": 1,
			overload: 1,
			"reconnect-churn": 1,
			"cert-rotation": 1,
		},
		thresholds: {
			maxSessionErrors: 50,
			maxDatagramErrors: 5000,
			maxStreamErrors: 2000,
			rssTrendMaxRel: 0.2,
			rssTrendMinAbsMb: 32,
			rssCeilMb: 1024,
			maxGapMs: 300_000,
		},
		phasePlan: [],
		baselineMetrics: {
			rssMb: 100,
			heapUsedMb: 24,
			fd: 20,
			sockets: 3,
			sessionsActive: 0,
			streamsActive: 0,
			sessionTasksActive: 0,
			streamTasksActive: 0,
			queuedBytesGlobal: 0,
		},
		mainLoad: {
			name: "soak-main",
			startedAtMs,
			endedAtMs: plannedEnd,
			durationMs: durationSeconds * 1000,
			timedOut: false,
			exitCode: 0,
			stdout: "load-client: PASS",
			stderr: "",
			sessionsOk: 100,
			accounting: null,
			sessionsErr: 0,
			datagramsSent: 1000,
			datagramsErr: 0,
			datagramsReceived: 800,
			streamsOpened: 400,
			streamsErr: 0,
			passLineSeen: true,
			requiredOperationClasses: [
				"datagram-echo",
				"uni-echo",
				"bidi-echo",
				"stream-reset",
				"stop-sending",
			],
			observedOperationCounts: {
				"datagram-echo": 100,
				"uni-echo": 100,
				"bidi-echo": 100,
				"stream-reset": 100,
				"stop-sending": 100,
			},
			observedReconnects: 0,
		},
		phaseRecords: [],
		trend: { pass: true, failures: [], phaseMedians: {}, steadyState: null },
		finalMetrics: {
			rssMb: 100,
			heapUsedMb: 24,
			fd: 20,
			sockets: 3,
			sessionsActive: 0,
			streamsActive: 0,
			peakSessions: 50,
			peakStreams: 75,
			sessionTasksActive: 0,
			streamTasksActive: 0,
			queuedBytesGlobal: 0,
		},
		samples: h7Samples(120, 100, durationSeconds * 1000 - 1).map((row) => ({
			...row,
			ts_ms: row.ts_ms - H7_STARTED_AT_MS + startedAtMs,
		})),
		initialStateHash: "",
		finalStateHash: "",
		segmentHash: "",
		...overrides,
	} as SegmentArtifact);
}

function withPhaseEvidence(
	doc: SegmentArtifact,
	slot = Math.floor((doc.durationSeconds * 1000) / 12),
) {
	doc.phasePlan = [
		"steady-state",
		"overload",
		"idle-peers",
		"reconnect-churn",
		"cert-rotation",
	].map((name, i) => ({
		name,
		startOffsetMs: slot * (2 * i + 1),
		durationMs: slot,
	}));
	doc.phaseRecords = doc.phasePlan.map(
		({ name, startOffsetMs, durationMs }) => {
			const startedAtMs = doc.startedAtMs + startOffsetMs;
			const endedAtMs = startedAtMs + durationMs;
			return {
				name,
				startedAtMs,
				endedAtMs,
				pass: true,
				notes: [],
				load:
					name === "steady-state"
						? undefined
						: {
								...structuredClone(doc.mainLoad),
								name,
								startedAtMs,
								endedAtMs,
								durationMs,
								observedReconnects: name === "reconnect-churn" ? 1 : 0,
							},
				rotationFingerprint:
					name === "cert-rotation" ? "a".repeat(64) : undefined,
			};
		},
	);
	// Independent vectors for the 100-session campaign and 500-session H7 fixtures.
	const h7 = doc.rates.sessions >= 500;
	const rates = doc.rates;
	const setup = (
		load: ChildLoad,
		name: string,
		clients: number,
		seconds: number,
		dg: number,
		st: number,
		limit: number,
		dgLimit: number,
		stLimit: number,
	) => {
		const n = clients + load.observedReconnects;
		load.name = name;
		load.sessionsOk = n;
		load.streamsOpened = 4 * n;
		for (const key of load.requiredOperationClasses)
			load.observedOperationCounts[key] = n;
		if (load !== doc.mainLoad) {
			load.datagramsSent = n;
			load.datagramsReceived = 0;
		}
		const mode = load.observedReconnects ? "reconnect" : "load";
		load.stdout = `\nload-client: mode=${mode} url=https://127.0.0.1:4333 sessions=${clients} duration=${seconds}s datagrams/s=${dg} streams/s=${st} payload_bytes=0 hold_ms=1000 skip_probes=false budgets(session=${limit}, datagram=${dgLimit}, stream=${stLimit})`;
		recordChild(load);
	};
	const seconds = Math.floor(slot / 1000);
	const maxSessionErrors = Math.ceil(rates.sessions / 2);
	doc.thresholds.maxSessionErrors = maxSessionErrors;
	setup(
		doc.mainLoad,
		"soak-main",
		rates.sessions,
		doc.durationSeconds,
		rates.datagramsPerSec,
		rates.streamsPerSec,
		maxSessionErrors,
		5000,
		2000,
	);
	setup(
		doc.phaseRecords[1]!.load!,
		"soak-overload",
		h7 ? 300 : 60,
		seconds,
		1000,
		10,
		h7 ? 180 : 36,
		10000,
		(h7 ? 1800 : 360) * seconds,
	);
	setup(
		doc.phaseRecords[2]!.load!,
		"soak-idle",
		h7 ? 100 : 20,
		seconds,
		0,
		0,
		h7 ? Math.ceil(rates.sessions / 10) : 10,
		0,
		0,
	);
	setup(
		doc.phaseRecords[3]!.load!,
		"soak-reconnect",
		h7 ? 175 : 40,
		seconds,
		1000,
		10,
		h7 ? 70 : 16,
		5000,
		2000,
	);
	setup(
		doc.phaseRecords[4]!.load!,
		"soak-post-rotation",
		h7 ? 125 : 30,
		seconds,
		h7 ? Math.floor(rates.datagramsPerSec * 0.4) : 50,
		2,
		h7 ? 50 : 12,
		5000,
		2000,
	);
	return refreshTrend(doc);
}
function refreshTrend(doc: SegmentArtifact) {
	doc.trend = evaluateTrendAndRecovery(
		doc.samples,
		doc.phaseRecords,
		512 * 1024 * 1024,
		doc.thresholds,
	);
	return seal(doc);
}

function writeCampaign(root: string): string {
	mkdirSync(root, { recursive: true });
	writeFileSync(
		join(root, "arbitrary-first.json"),
		JSON.stringify(segment(1)),
		"utf8",
	);
	writeFileSync(
		join(root, "arbitrary-second.json"),
		JSON.stringify(segment(2)),
		"utf8",
	);
	return root;
}

/** A GitHub Actions expression. Built rather than written literally so the
 * `${` sigil never appears inside a plain string. */
const gh = (body: string): string => `${"$"}{{ ${body} }}`;

const H7_SHA = "a".repeat(40);
const H7_REF = `refs/tags/h7-batch-delivery-${H7_SHA}`;
const H7_TOKEN = "h7-continuity-token";
const H7_SEED = "h7-campaign-seed";
const H7_DURATION_SECONDS = 7200;
const H7_RSS_CEIL_MB = 1750;
const H7_STARTED_AT_MS = 1_700_000_000_000;
/** The sampler ticks every 30s, so a real 2h segment carries ~240 samples. */
const H7_SAMPLE_COUNT = 240;

/** `count` samples spread evenly across `spanMs`, defaulting to the real 30s
 * sampler cadence. Spreading is separable from counting because the verifier
 * gates on both, and a series can satisfy one without the other. */
function h7Samples(
	count: number,
	rssMb = 1200,
	spanMs = (count - 1) * 30_000,
): Sample[] {
	const step = count > 1 ? spanMs / (count - 1) : 0;
	return Array.from({ length: count }, (_, index) => ({
		ts_ms: H7_STARTED_AT_MS + Math.round(index * step),
		phase: "main-load",
		rss: rssMb,
		heapUsedMb: 40,
		fd: 30,
		sockets: 4,
		sessions: 500,
		streams: 20,
		sessionTasks: 500,
		streamTasks: 20,
		queued: 0,
	}));
}

const H7_EXPECTATIONS: H7HostedExpectations = {
	sha: H7_SHA,
	batch: 64,
	rssCeilMb: H7_RSS_CEIL_MB,
	durationSeconds: H7_DURATION_SECONDS,
	seed: H7_SEED,
	continuityToken: H7_TOKEN,
	workflowRef: H7_REF,
};

/** A hosted-H7 segment: one 1/1 self-hosted dedicated fixed-profile segment
 * carrying every field `verify-h7-hosted` binds. Overrides are applied at the
 * top level, so a negative case supplies the whole replacement sub-object. */
function h7Segment(overrides: Record<string, unknown> = {}): SegmentArtifact {
	const base = segment(1, {
		startedAtMs: H7_STARTED_AT_MS,
		durationSeconds: H7_DURATION_SECONDS,
	});
	const mainLoad = base.mainLoad;
	const requestedSessions =
		(overrides.rates as SegmentArtifact["rates"] | undefined)?.sessions ?? 500;
	return withPhaseEvidence({
		...base,
		observedOperationCounts: {
			...base.observedOperationCounts,
			"datagram-echo": requestedSessions,
			"uni-echo": requestedSessions,
			"bidi-echo": requestedSessions,
			"stream-reset": requestedSessions,
			"stop-sending": requestedSessions,
		},
		segmentCount: 1,
		previousFinalHash: null,
		durationSeconds: H7_DURATION_SECONDS,
		// A realistic 2h wall span, not the 1s the first draft carried: the
		// declared duration is cross-checked against it.
		startedAtMs: H7_STARTED_AT_MS,
		endedAtMs: H7_STARTED_AT_MS + H7_DURATION_SECONDS * 1000,
		candidateRef: H7_REF,
		seed: H7_SEED,
		continuityTokenDigest: createHash("sha256").update(H7_TOKEN).digest("hex"),
		runnerType: "self-hosted",
		runnerMode: "dedicated",
		runnerProfile: "h7-fixed-large",
		source: { head: H7_SHA, dirty: false },
		workflowSource: { ref: H7_REF, sha: H7_SHA },
		rates: { sessions: 500, datagramsPerSec: 500, streamsPerSec: 5 },
		thresholds: {
			maxSessionErrors: 250,
			maxDatagramErrors: 5000,
			maxStreamErrors: 2000,
			rssTrendMaxRel: 0.3,
			rssTrendMinAbsMb: 32,
			rssCeilMb: H7_RSS_CEIL_MB,
			maxGapMs: 300_000,
		},
		debugKnobs: {
			heapDebug: false,
			heapDebugIntervalMs: 60_000,
			committedAbortMb: 2200,
		},
		h7Delivery: {
			datagramBatchRequested: "64",
			datagramBatchResolved: 64,
			payloadDeliveryRequested: null,
			payloadDeliveryResolved: "arraybuffer",
			diagnosticsEnabled: false,
			diagnostics: null,
			datagramsSent: 1_000_000,
			datagramsReceived: 990_000,
			deliveryRatio: 0.99,
		},
		mainLoad: {
			...mainLoad,
			sessionsOk: 500,
			datagramsSent: 1_000_000,
			datagramsReceived: 990_000,
		},
		samples: h7Samples(H7_SAMPLE_COUNT),
		...overrides,
	} as unknown as SegmentArtifact);
}

/** Write one segment plus the aggregate `aggregateSegments` derives from it,
 * optionally tampering with the aggregate after it was sealed. */
function writeH7Pair(
	label: string,
	seg: SegmentArtifact,
	mutateAggregate: (aggregate: Record<string, unknown>) => void = () => {},
): { aggregatePath: string; segmentPath: string } {
	const root = mkdtempSync(join(tmpdir(), `soak-h7-${label}-`));
	tempRoots.push(root);
	// Only explicitly malformed fixtures pair a pristine aggregate with a bad segment.
	const aggregate = aggregateSegments([seg]) as unknown as Record<
		string,
		unknown
	>;
	mutateAggregate(aggregate);
	const aggregatePath = join(root, "soak-aggregate-2h.json");
	const segmentPath = join(root, "soak-artifacts-seg-01-of-01.json");
	writeFileSync(aggregatePath, JSON.stringify(aggregate, null, 2), "utf8");
	writeFileSync(segmentPath, JSON.stringify(seg, null, 2), "utf8");
	return { aggregatePath, segmentPath };
}

function writeMalformedH7Pair(label: string, seg: SegmentArtifact) {
	const paths = writeH7Pair(label, h7Segment());
	writeFileSync(paths.segmentPath, JSON.stringify(seg), "utf8");
	return paths;
}

// Infrastructure failures cannot count as CLI validation failures.
function runBounded(
	command: string,
	args: string[],
	env: NodeJS.ProcessEnv = process.env,
	timeout = 5000,
) {
	const result = spawnSync(command, args, {
		cwd: ROOT,
		encoding: "utf8",
		env,
		timeout,
		killSignal: "SIGKILL",
	});
	if (result.error) throw result.error;
	if (result.signal || result.status === null)
		throw new Error(`soak subprocess terminated by ${result.signal}`);
	return result;
}

function runValidator(overrides: Record<string, string | undefined> = {}) {
	const env: Record<string, string> = {};
	for (const [key, value] of Object.entries(process.env)) {
		if (value !== undefined) env[key] = value;
	}
	Object.assign(env, {
		CANDIDATE_COMMIT: "a".repeat(40),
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
		HEAP_DEBUG: "0",
		WORKFLOW_REF: "refs/heads/main",
		WORKFLOW_SHA: "b".repeat(40),
	});
	for (const [key, value] of Object.entries(overrides)) {
		if (value === undefined) delete env[key];
		else env[key] = value;
	}
	return runBounded("bash", [VALIDATOR], env);
}

/** The fixed hosted-H7 lane tuple the validator pins before any setup runs. */
function runH7Validator(overrides: Record<string, string | undefined> = {}) {
	return runValidator({
		CANDIDATE_COMMIT: H7_SHA,
		CANDIDATE_REF: H7_REF,
		WORKFLOW_REF: H7_REF,
		WORKFLOW_SHA: H7_SHA,
		ACTUAL_HEAD: H7_SHA,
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

function runAggregate(
	input: string,
	output: string,
	overrides: Record<string, string> = {},
) {
	return spawnSync(process.execPath, [HARNESS, "aggregate", input], {
		cwd: ROOT,
		encoding: "utf8",
		env: { ...process.env, ...overrides, SOAK_AGGREGATE_OUT: output },
		timeout: 5000,
		killSignal: "SIGKILL",
	});
}

describe("soak campaign integrity", () => {
	test("runLoadClient parses structured operation evidence", async () => {
		const load = segment(1).mainLoad;
		const result = await printed(load.stdout);
		expect(result.passLineSeen).toBe(true);
		expect(result.requiredOperationClasses).toEqual([
			"datagram-echo",
			"uni-echo",
			"bidi-echo",
			"stream-reset",
			"stop-sending",
		]);
		expect(result.observedOperationCounts).toEqual({
			"datagram-echo": 100,
			"uni-echo": 100,
			"bidi-echo": 100,
			"stream-reset": 100,
			"stop-sending": 100,
		});
		expect(result.accounting).toEqual(load.accounting);

		// Parser-only fixture. Unequal probe outcomes are deliberately unsuitable
		// as release evidence but must retain their identities for diagnostics.
		load.observedOperationCounts = {
			"datagram-echo": 100,
			"uni-echo": 99,
			"bidi-echo": 98,
			"stream-reset": 97,
			"stop-sending": 96,
		};
		load.streamsErr = 10;
		const partial = await printed(
			recordChild(load, { streamAttempts: 400, streamSuccesses: 390 }).stdout,
		);
		expect(partial.observedOperationCounts, "distinct probe classes").toEqual({
			"datagram-echo": 100,
			"uni-echo": 99,
			"bidi-echo": 98,
			"stream-reset": 97,
			"stop-sending": 96,
		});
	});

	async function printed(stdout: string) {
		const { runLoadClient } = await import("./soak-addon.ts");
		return runLoadClient(
			"structured-summary",
			[
				process.execPath,
				"-e",
				`if(process.env.LOAD_SOAK_ACCOUNTING==="1")process.stdout.write(${JSON.stringify(stdout)})`,
			],
			2000,
		);
	}

	test("runLoadClient parses structured reconnect evidence", async () => {
		const result = await printed(segment(1).phaseRecords[3]!.load!.stdout);
		expect(result.observedReconnects).toBe(1);
		const more = segment(1).phaseRecords[3]!.load!;
		more.observedReconnects = 3;
		more.sessionsOk += 2;
		more.datagramsSent += 2;
		more.streamsOpened += 8;
		for (const key of more.requiredOperationClasses)
			more.observedOperationCounts[key] += 2;
		const repeated = await printed(recordChild(more).stdout);
		expect(repeated.observedReconnects, "count repeated reconnects").toBe(3);
		more.observedReconnects = 4;
		more.sessionsOk++;
		more.datagramsSent++;
		more.streamsOpened += 4;
		for (const key of more.requiredOperationClasses)
			more.observedOperationCounts[key]++;
		const fourth = await printed(recordChild(more).stdout);
		expect(fourth.observedReconnects, "preserve the fourth reconnect").toBe(4);
	});

	test("soak rejects absent, aliased or contradictory child evidence", async () => {
		const valid = segment(1).mainLoad.stdout;
		for (const [label, invalid] of [
			[
				"missing total stream line",
				valid.replace(/^load-client: streams opened=.*\n/m, ""),
			],
			[
				"aliased load stream line",
				valid.replace("streams opened=400", "load streams opened=400"),
			],
			[
				"duplicate total",
				valid.replace(
					"load-client: PASS",
					"load-client: streams opened=400 err=0\nload-client: PASS",
				),
			],
			["contradictory status", valid + "load-client: FAIL\n"],
			["duplicate pass", valid + "load-client: PASS\n"],
			[
				"missing terminal report",
				valid.replace(/^load-client: accounting.*\n/m, ""),
			],
			[
				"mismatched receipt",
				valid.replace('"datagramsReceived":800', '"datagramsReceived":7'),
			],
			["missing datagram error", valid.replace("sent=1000 err=0", "sent=10")],
			["incomplete classes", valid.replace('"uni-echo",', "")],
			[
				"missing pass verdict",
				valid.replace("load-client: PASS", "load-client: FAIL"),
			],
			[
				"unsafe clock",
				valid.replace("maxLagNs=0", "maxLagNs=9007199254740992"),
			],
		] as const) {
			expect((await printed(invalid)).passLineSeen, label).toBe(false);
		}
	});

	test("computeSegmentObservedOperationCounts uses actual reconnect counts", () => {
		const mainLoad = segment(1).mainLoad;
		const reconnectPhase = {
			name: "reconnect-churn",
			startedAtMs: 0,
			endedAtMs: 1,
			pass: true,
			notes: [],
			load: {
				...mainLoad,
				observedReconnects: 0,
			},
		};
		const rotationPhase = {
			name: "cert-rotation",
			startedAtMs: 1,
			endedAtMs: 2,
			pass: true,
			notes: [],
			rotationFingerprint: "fingerprint",
		};

		expect(
			computeSegmentObservedOperationCounts(mainLoad, [
				reconnectPhase,
				rotationPhase,
			]),
		).toMatchObject({
			"reconnect-churn": 0,
			"cert-rotation": 1,
		});
		expect(
			computeSegmentObservedOperationCounts(mainLoad, [
				{
					...reconnectPhase,
					load: {
						...mainLoad,
						observedReconnects: 3,
					},
				},
				rotationPhase,
			]),
		).toMatchObject({
			"reconnect-churn": 3,
			"cert-rotation": 1,
		});
	});

	test("soak binds each raw invocation to its campaign after resealing", () => {
		const check = (edit: (doc: SegmentArtifact) => void) => {
			const doc = h7Segment();
			edit(doc);
			return aggregateSegments([seal(doc)]).status;
		};
		expect(
			check(() => {}),
			"matching workload",
		).toBe("pass");
		const rewrite =
			(index: number, from: string, to: string) => (doc: SegmentArtifact) => {
				const child = index < 0 ? doc.mainLoad : doc.phaseRecords[index]!.load!;
				if (!child.stdout.includes(from))
					throw Error("broken workload fixture");
				child.stdout = child.stdout.replace(from, to);
			};
		expect(
			() => check(rewrite(-1, "duration=7200s", "duration=1s")),
			"raw primary duration",
		).toThrow("wrong soak invocation: soak-main");
		expect(
			() => check(rewrite(-1, "datagrams/s=500", "datagrams/s=0")),
			"header datagram rate",
		).toThrow("wrong soak invocation: soak-main");
		expect(
			() => check(rewrite(-1, "streams/s=5", "streams/s=0")),
			"header stream rate",
		).toThrow("wrong soak invocation: soak-main");
		expect(
			() => check(rewrite(-1, "session=250", "session=999")),
			"header admission budget",
		).toThrow("wrong soak invocation: soak-main");
		expect(
			() => check(rewrite(1, ":4333 ", ":4334 ")),
			"overload target",
		).toThrow("wrong soak invocation: soak-overload");
		expect(
			() => check(rewrite(1, "stream=1080000", "stream=1080001")),
			"overload budget",
		).toThrow("wrong soak invocation: soak-overload");
		expect(
			() => check(rewrite(2, "streams/s=0", "streams/s=1")),
			"active idle peers",
		).toThrow("wrong soak invocation: soak-idle");
		expect(
			() => check(rewrite(3, "sessions=175 duration", "sessions=176 duration")),
			"reconnect worker count",
		).toThrow("wrong soak invocation: soak-reconnect");
		expect(
			() => check(rewrite(4, "datagrams/s=200", "datagrams/s=199")),
			"rotation rate",
		).toThrow("wrong soak invocation: soak-post-rotation");
		expect(
			() =>
				check((d) => {
					d.phaseRecords[3]!.load!.name = "soak-idle";
				}),
			"wrong child label",
		).toThrow("wrong soak child role: soak-reconnect");
		expect(
			() =>
				check((d) => {
					d.rates.streamsPerSec = 5.1;
				}),
			"fractional request",
		).toThrow("invalid soak workload rates");
		expect(
			() =>
				check((d) => {
					d.thresholds.maxStreamErrors++;
					d.mainLoad.stdout = d.mainLoad.stdout.replace(
						"stream=2000)",
						"stream=2001)",
					);
				}),
			"raised campaign budget",
		).toThrow("soak workload count budgets disagree");
		expect(
			() =>
				check((d) => {
					for (const child of [
						d.mainLoad,
						...d.phaseRecords.map((p) => p.load),
					])
						if (child) child.stdout = child.stdout.replace(":4333 ", ":65536 ");
				}),
			"invalid peer port",
		).toThrow("invalid main soak endpoint");
	});
	test("soak binds scheduled offsets and elapsed phase time", () => {
		const check = (edit: (doc: SegmentArtifact) => void) => {
			const doc = h7Segment();
			edit(doc);
			return aggregateSegments([refreshTrend(doc)]).status;
		};
		expect(
			() =>
				check((d) => {
					d.phasePlan[0]!.durationMs--;
				}),
			"slot below duration floor",
		).toThrow("invalid soak phase slot");
		expect(
			() =>
				check((d) => {
					d.phasePlan[1]!.startOffsetMs = -1;
				}),
			"forged schedule offset",
		).toThrow("invalid soak plan timing: overload");
		expect(
			() =>
				check((d) => {
					d.phasePlan[2]!.durationMs++;
				}),
			"different slot",
		).toThrow("invalid soak plan timing: idle-peers");
		expect(
			() =>
				check((d) => {
					d.phaseRecords[1]!.startedAtMs--;
				}),
			"early phase",
		).toThrow("premature soak phase: overload");
		expect(
			() =>
				check((d) => {
					const p = d.phaseRecords[0]!;
					p.endedAtMs = p.startedAtMs + 89999;
				}),
			"short warm window",
		).toThrow("invalid steady-state window");
		expect(
			check((d) => {
				const p = d.phaseRecords[0]!;
				p.endedAtMs = p.startedAtMs + 90000;
			}),
			"capped steady duration",
		).toBe("pass");
		expect(
			() =>
				check((d) => {
					const a = d.phaseRecords[1]!.load!;
					a.durationMs = 1;
					a.endedAtMs = a.startedAtMs + 1;
				}),
			"one millisecond overload",
		).toThrow("truncated soak workload: soak-overload");
		expect(
			() =>
				check((d) => {
					const a = d.phaseRecords[4]!.load!;
					a.durationMs--;
					a.endedAtMs--;
				}),
			"rotation just short",
		).toThrow("truncated soak workload: soak-post-rotation");
	});
	test("soak accepts an explicit phase slot extending past a short main run", () => {
		const doc = segment(1, {
			segmentCount: 1,
			durationSeconds: 45,
			endedAtMs: 221000,
		});
		doc.samples = h7Samples(220, 100, 219000).map((row) => ({
			...row,
			ts_ms: row.ts_ms - H7_STARTED_AT_MS + doc.startedAtMs,
		}));
		const short = withPhaseEvidence(doc, 20000);
		expect(short.phaseRecords[4]!.startedAtMs).toBeGreaterThan(
			short.mainLoad.endedAtMs,
		);
		expect(aggregateSegments([short]).status, "extended phase plan").toBe(
			"pass",
		);
	});
	test("soak live verdict preserves failed evidence and rejects a substituted command", () => {
		const valid = h7Segment();
		expect(finalizeSoakSegment(valid)).toBeUndefined();
		expect(valid.status).toBe("pass");
		const bad = h7Segment();
		bad.mainLoad.stdout = bad.mainLoad.stdout.replace(
			"streams/s=5",
			"streams/s=0",
		);
		const wire = bad.mainLoad.stdout;
		expect(finalizeSoakSegment(bad), "live command verdict").toBe(
			"Error: wrong soak invocation: soak-main",
		);
		expect(bad.status, "live rejection status").toBe("fail");
		expect(bad.mainLoad.stdout, "retain failed command").toBe(wire);
		expect(bad.segmentHash, "hash failed verdict").toBe(
			sha256Hex({ ...bad, segmentHash: undefined }),
		);
		const failed = h7Segment();
		failed.status = "fail";
		expect(finalizeSoakSegment(failed)).toBeUndefined();
		expect(failed.status, "keep earlier failure").toBe("fail");
	});

	test("soak replay enforces independent memory policy after resealing", () => {
		const check = (limits: Partial<SegmentArtifact["thresholds"]>) => {
			const doc = h7Segment();
			Object.assign(doc.thresholds, limits);
			return aggregateSegments([refreshTrend(doc)]);
		};
		expect(check({}).status).toBe("pass");
		expect(
			check({ rssTrendMaxRel: 0.29, rssTrendMinAbsMb: 31, rssCeilMb: 1749 })
				.status,
		).toBe("pass");
		expect(() => check({ rssTrendMaxRel: 0.3001 })).toThrow(
			"relative drift allowance",
		);
		expect(() => check({ rssTrendMinAbsMb: 32.01 })).toThrow(
			"absolute drift allowance",
		);
		expect(() => check({ rssCeilMb: 1750.01 })).toThrow(
			"load-proportional ceiling",
		);
		expect(() => check({ rssCeilMb: 0 })).toThrow("load-proportional ceiling");
	});

	test("soak replay enforces disjoint admission, datagram and stream boundaries", () => {
		const replay = (edit: (load: ChildLoad) => void, phase = 1) => {
			const doc = h7Segment();
			const load = doc.phaseRecords[phase]!.load!;
			edit(load);
			return aggregateSegments([seal(doc)]).status;
		};
		const admissions = (errors: number) => (load: ChildLoad) => {
			load.sessionsOk = 300 - errors;
			load.sessionsErr = errors;
			for (const key of load.requiredOperationClasses)
				load.observedOperationCounts[key] = load.sessionsOk;
			recordChild(load);
		};
		expect(replay(admissions(30)), "10 percent of 300 admissions").toBe("pass");
		expect(() => replay(admissions(31)), "31 of 300 admissions").toThrow(
			"failed soak child: overload",
		);
		const datagrams = (errors: number) => (load: ChildLoad) => {
			// All probes were sent. Failed echoes count once, not as sent plus failed.
			load.datagramsSent = 2000;
			load.datagramsReceived = 1500;
			load.datagramsErr = errors;
			load.observedOperationCounts["datagram-echo"] = load.sessionsOk - errors;
			recordChild(load, {
				datagramAttempts: 2000,
				datagramSuccesses: 2000 - errors,
			});
		};
		expect(replay(datagrams(100)), "100 of 2000 datagram outcomes").toBe(
			"pass",
		);
		expect(
			() => replay(datagrams(101)),
			"101 of 2000 datagram outcomes",
		).toThrow("failed soak child: overload");
		const afterOpen =
			(attempts: number, errors: number) => (load: ChildLoad) => {
				load.streamsOpened = attempts;
				load.streamsErr = errors;
				recordChild(load, {
					streamAttempts: attempts,
					streamSuccesses: attempts - errors,
				});
			};
		expect(replay(afterOpen(3100, 1860)), "60 percent after open").toBe("pass");
		expect(
			() => replay(afterOpen(3100, 1861)),
			"overload overlapping failures",
		).toThrow("failed soak child: overload");
		expect(replay(afterOpen(600, 30), 4), "5 percent after open").toBe("pass");
		expect(
			() => replay(afterOpen(600, 31), 4),
			"rotation overlapping failures",
		).toThrow("failed soak child: cert-rotation");
		const beforeOpen = (load: ChildLoad) => {
			load.streamsOpened = 570;
			load.streamsErr = 30;
			recordChild(load);
		};
		expect(replay(beforeOpen, 4), "30 failures before opening").toBe("pass");
	});

	test("soak replay rejects missing or irreconcilable operation counts", () => {
		const check = (edit: (load: ChildLoad) => void) => {
			const doc = h7Segment();
			const child = doc.phaseRecords[1]!.load!;
			edit(child);
			return aggregateSegments([seal(doc)]);
		};
		expect(
			() =>
				check((load) => {
					load.accounting = null;
				}),
			"missing persisted outcomes",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) => {
					load.stdout = "";
				}),
			"missing raw child",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) => {
					load.streamsOpened++;
				}),
			"resealed opening mismatch",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) => {
					load.accounting!.streamAttempts++;
				}),
			"resealed terminal mismatch",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { sessions: 0 })),
			"missing session denominator",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { suites: 0 })),
			"missing successful suites",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { streamAttempts: 0 })),
			"missing stream denominator",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { datagramAttempts: 0 })),
			"missing datagram denominator",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) =>
					recordChild(load, {
						streamFailures: 1,
						streamAttempts: load.streamsOpened + 1,
					}),
				),
			"unreported stream error",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) =>
					recordChild(load, {
						datagramFailures: 1,
						datagramAttempts: load.datagramsSent + 1,
					}),
				),
			"unreported datagram error",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { probeSends: 299 })),
			"echo without send",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) =>
					recordChild(load, {
						loadStreams: 1,
						streamAttempts: 1201,
						streamSuccesses: 1201,
					}),
				),
			"openings below successful probes",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { streamAttempts: 1201 })),
			"unbalanced stream outcomes",
		).toThrow("failed soak child: overload");
		expect(
			() => check((load) => recordChild(load, { datagramAttempts: 301 })),
			"unbalanced datagram outcomes",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) =>
					recordChild(load, { streamAttempts: 1201, streamSuccesses: 1201 }),
				),
			"fabricated workload successes",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) => {
					load.sessionsErr = 1;
					recordChild(load, { sessions: 300 });
					load.stdout = load.stdout.replace(
						"sessions=301 duration",
						"sessions=300 duration",
					);
				}),
			"missing attempted session",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) =>
					recordChild(load, { datagramAttempts: 301, datagramSuccesses: 301 }),
				),
			"unbalanced probe sends",
		).toThrow("failed soak child: overload");
		expect(
			() =>
				check((load) => {
					load.streamsOpened = 1196;
					load.datagramsSent = 299;
					for (const key of load.requiredOperationClasses)
						load.observedOperationCounts[key] = 299;
					recordChild(load, { suites: 299, probeSends: 299, loadStreams: 0 });
				}),
			"suite count below admissions",
		).toThrow("failed soak child: overload");
	});

	test("R5E28 reconstructs phases, child exits and trend from resealed evidence", () => {
		const check = (edit: (doc: SegmentArtifact) => void) => {
			const doc = h7Segment();
			edit(doc);
			return aggregateSegments([seal(doc)]);
		};
		expect(check(() => {}).status).toBe("pass");
		expect(() =>
			check((d) => {
				d.phaseRecords = [];
			}),
		).toThrow("incomplete soak phase list");
		expect(() =>
			check((d) => {
				d.phasePlan.pop();
			}),
		).toThrow("incomplete soak phase list");
		expect(() =>
			check((d) => {
				d.phaseRecords[1]!.name = "idle-peers";
			}),
		).toThrow("soak phase order mismatch");
		expect(() =>
			check((d) => {
				d.phasePlan[1]!.name = "idle-peers";
			}),
		).toThrow("soak phase order mismatch");
		expect(() =>
			check((d) => {
				d.phaseRecords[1]!.pass = false;
			}),
		).toThrow("soak phase reported failure: overload");
		expect(() =>
			check((d) => {
				d.phaseRecords[2]!.startedAtMs = d.startedAtMs;
			}),
		).toThrow("invalid soak phase interval: idle-peers");
		expect(() =>
			check((d) => {
				d.mainLoad.sessionsErr = 20;
			}),
		).toThrow("main load failed its SLO");
		expect(() =>
			check((d) => {
				d.phaseRecords[1]!.load!.exitCode = 101;
			}),
		).toThrow("failed soak child: overload");
		expect(() =>
			check((d) => {
				delete d.phaseRecords[4]!.load;
			}),
		).toThrow("failed soak child: cert-rotation");
		expect(() =>
			check((d) => {
				d.phaseRecords[4]!.rotationFingerprint = "";
			}),
		).toThrow("invalid rotation fingerprint");
		expect(() =>
			check((d) => {
				d.observedOperationCounts["reconnect-churn"]++;
			}),
		).toThrow("soak operation count differs from source: reconnect-churn");
		expect(() =>
			check((d) => {
				d.mainLoad.observedOperationCounts["uni-echo"]++;
			}),
		).toThrow("soak operation count differs from source: uni-echo");
		expect(() =>
			check((d) => {
				d.thresholds.rssCeilMb = -1;
			}),
		).toThrow("invalid soak trend thresholds");
		expect(() =>
			check((d) => {
				d.samples[1]!.ts_ms = d.startedAtMs - 1;
			}),
		).toThrow("invalid sample chronology");
		expect(() =>
			check((d) => {
				d.samples[4]!.ts_ms = d.samples[2]!.ts_ms;
			}),
		).toThrow("invalid sample chronology");
		expect(() =>
			check((d) => {
				d.samples = [];
			}),
		).toThrow("soak trend replay failed: no samples collected");
		expect(() =>
			check((d) => {
				d.phaseRecords[1]!.load!.sessionsErr = -1;
			}),
		).toThrow("failed soak child: overload invalid counter");
		expect(() =>
			check((d) => {
				d.phaseRecords[2]!.load!.durationMs = 0;
			}),
		).toThrow("failed soak child: idle-peers");
		expect(() =>
			check((d) => {
				d.phaseRecords[3]!.load!.requiredOperationClasses = [];
			}),
		).toThrow("failed soak child: reconnect-churn");
		expect(() =>
			check((d) => {
				d.phaseRecords[3]!.load!.observedOperationCounts["uni-echo"] = 0.5;
			}),
		).toThrow(
			"failed soak child: reconnect-churn invalid operation count for uni-echo",
		);
		expect(
			check((d) => {
				d.phaseRecords[1]!.load!.streamsErr = 1800;
				recordChild(d.phaseRecords[1]!.load!);
			}).status,
		).toBe("pass");
		expect(() =>
			check((d) => {
				d.phaseRecords[1]!.load!.streamsErr = 1801;
				recordChild(d.phaseRecords[1]!.load!);
			}),
		).toThrow("failed soak child: overload");
		expect(() =>
			check((d) => {
				d.phaseRecords[4]!.load!.streamsErr = 27;
				recordChild(d.phaseRecords[4]!.load!);
			}),
		).toThrow("failed soak child: cert-rotation");
		expect(() =>
			check((d) => {
				d.trend.pass = false;
			}),
		).toThrow("recorded soak trend differs from replay");
		expect(() =>
			check((d) => {
				d.trend.phaseMedians.tail!.fd++;
			}),
		).toThrow("recorded soak trend differs from replay");
		expect(() =>
			check((d) => {
				d.thresholds.rssCeilMb = 1199;
			}),
		).toThrow("soak trend replay failed: peak charged memory");
	});

	test("R5E23 verifies both state digests even when outer hash and chain agree", () => {
		const first = segment(1);
		const second = segment(2);
		expect(aggregateSegments([first, second]).status).toBe("pass");
		const badInitial = resealEnvelope({
			...first,
			initialStateHash: "e".repeat(64),
		});
		expect(() => aggregateSegments([badInitial, second])).toThrow(
			"segment 1 initial state hash mismatch",
		);
		const badFinal = resealEnvelope({
			...first,
			finalStateHash: "f".repeat(64),
		});
		const linked = resealEnvelope({
			...second,
			previousFinalHash: badFinal.finalStateHash,
		});
		expect(() => aggregateSegments([badFinal, linked])).toThrow(
			"segment 1 final state hash mismatch",
		);
		expect(() => aggregateSegments([first, linked])).toThrow(
			"segment 2 previousFinalHash does not chain from segment 1",
		);
	});

	test("aggregate requires elapsed main load inside a full segment after resealing", () => {
		const base = h7Segment();
		const check = (patch: Partial<SegmentArtifact["mainLoad"]>) =>
			aggregateSegments([
				seal({ ...base, mainLoad: { ...base.mainLoad, ...patch } }),
			]);
		expect(check({}).status).toBe("pass");
		expect(
			() =>
				check({
					endedAtMs: base.mainLoad.endedAtMs - 1,
					durationMs: base.mainLoad.durationMs - 1,
				}),
			"elapsed duration underdrive",
		).toThrow("main load shorter than declared");
		expect(
			() => check({ durationMs: base.mainLoad.durationMs - 1 }),
			"inconsistent elapsed summary",
		).toThrow("main load duration mismatch");
		expect(
			() =>
				check({
					startedAtMs: base.startedAtMs - 1,
					durationMs: base.mainLoad.durationMs + 1,
				}),
			"start before segment",
		).toThrow("main load outside segment");
		expect(
			() =>
				check({
					endedAtMs: base.endedAtMs + 1,
					durationMs: base.mainLoad.durationMs + 1,
				}),
			"end after segment",
		).toThrow("main load outside segment");
		expect(
			() => check({ startedAtMs: base.startedAtMs + 0.5 }),
			"fractional interval",
		).toThrow("invalid interval timestamps");
		expect(
			() => check({ timedOut: true }),
			"timed out even with status zero",
		).toThrow("main load did not complete successfully");
		expect(() => check({ exitCode: 101 }), "crashed main load").toThrow(
			"main load did not complete successfully",
		);
		expect(() => check({ passLineSeen: false }), "no pass marker").toThrow(
			"main load did not complete successfully",
		);
		expect(
			() =>
				aggregateSegments([seal({ ...base, endedAtMs: base.endedAtMs - 1 })]),
			"short segment despite full claim",
		).toThrow("wall span is shorter than the declared duration");
		expect(
			() => aggregateSegments([seal({ ...base, durationSeconds: 0 })]),
			"zero segment declaration",
		).toThrow("invalid durationSeconds");
		expect(
			() => aggregateSegments([seal({ ...base, durationSeconds: 1.5 })]),
			"fractional segment declaration",
		).toThrow("invalid durationSeconds");
	});

	test("R5E29 rejects unequal planned segment durations despite a valid chain", () => {
		const initial = segment(1, { durationSeconds: 17280 });
		const next = (durationSeconds: number) =>
			segment(2, {
				durationSeconds,
				startedAtMs: initial.endedAtMs + 500,
				previousFinalHash: initial.finalStateHash,
			});
		expect(aggregateSegments([initial, next(17280)]).totalDurationSeconds).toBe(
			34560,
		);
		expect(() => aggregateSegments([initial, next(17279)])).toThrow(
			"segment 2 durationSeconds drifted from segment 1",
		);
		expect(() => aggregateSegments([initial, next(17281)])).toThrow(
			"segment 2 durationSeconds drifted from segment 1",
		);
	});
	test("soak respects the recorded continuity limit and skew after resealing", () => {
		const check = (limit: number, delta: number) => {
			const a = segment(1);
			const b = segment(2, { startedAtMs: a.endedAtMs + delta });
			a.thresholds.maxGapMs = b.thresholds.maxGapMs = limit;
			return aggregateSegments([seal(a), seal(b)]).status;
		};
		expect(check(300000, 300000), "maximum gap").toBe("pass");
		expect(() => check(300000, 300001), "over hard gap").toThrow(
			"gap 300001ms exceeded 300000ms",
		);
		expect(check(10, 10), "exact recorded gap").toBe("pass");
		expect(() => check(10, 11), "over recorded gap").toThrow(
			"gap 11ms exceeded 10ms",
		);
		expect(check(0, 0), "contiguous only").toBe("pass");
		expect(() => check(0, 1), "one millisecond gap").toThrow(
			"gap 1ms exceeded 0ms",
		);
		expect(check(0, -5000), "allowed skew").toBe("pass");
		expect(() => check(0, -5001), "over skew").toThrow("overlaps segment 1");
		expect(() => check(300001, 0), "forged gap ceiling").toThrow(
			"invalid recorded soak gap limit",
		);
		expect(() => check(-1, 0), "negative limit").toThrow(
			"invalid recorded soak gap limit",
		);
		expect(() => check(1.5, 0), "fractional limit").toThrow(
			"invalid recorded soak gap limit",
		);
	});
	test("soak CLI rejects continuity overrides that could bypass replay", () => {
		const root = mkdtempSync(join(tmpdir(), "soak-gap-"));
		tempRoots.push(root);
		const input = writeCampaign(join(root, "input"));
		const attempt = (gap: string, skew: string) =>
			runAggregate(input, join(root, "output.json"), {
				SOAK_MAX_SEGMENT_GAP_MS: gap,
				SOAK_MAX_SEGMENT_OVERLAP_SKEW_MS: skew,
			});
		expect(attempt("500", "0").status, "valid narrower gap").toBe(0);
		const strict = attempt("499", "0");
		expect(strict.status, "stricter ambient gap").toBe(1);
		expect(strict.stderr).toContain("gap 500ms exceeded 499ms");
		for (const [gap, skew, key] of [
			["300000x", "5000", "SOAK_MAX_SEGMENT_GAP_MS"],
			["300001", "5000", "SOAK_MAX_SEGMENT_GAP_MS"],
			["300000", "nonsense", "SOAK_MAX_SEGMENT_OVERLAP_SKEW_MS"],
			["300000", "5001", "SOAK_MAX_SEGMENT_OVERLAP_SKEW_MS"],
		] as const) {
			const result = attempt(gap, skew);
			expect(result.status, "invalid override " + gap + "/" + skew).toBe(1);
			expect(result.stderr).toContain("invalid continuity limit: " + key);
		}
	}, 15000);

	test("aggregateSegments accepts a contiguous hash chain", () => {
		const aggregate = aggregateSegments([segment(2), segment(1)]);
		expect(aggregate.status).toBe("pass");
		expect(aggregate.segmentCount).toBe(2);
		expect(aggregate.segments.map((item) => item.file)).toEqual([
			"soak-segment-01-of-02.json",
			"soak-segment-02-of-02.json",
		]);
	});

	test("aggregateSegments rejects commit drift, time gaps, and compiler drift", () => {
		const unexpectedPredecessor = segment(1, {
			previousFinalHash: "unexpected-predecessor",
		});
		expect(() =>
			aggregateSegments([unexpectedPredecessor, segment(2)]),
		).toThrow("segment 1 cannot have a predecessor");

		const commitDrift = segment(2, {
			candidateCommit: "c".repeat(40),
			actualCommit: "c".repeat(40),
		});
		expect(() => aggregateSegments([segment(1), commitDrift])).toThrow(
			"commit drifted",
		);

		const timeGap = segment(2, { startedAtMs: 22_001_001 });
		expect(() => aggregateSegments([segment(1), timeGap])).toThrow("gap");

		const compilerDrift = segment(2, {
			toolchain: {
				...segment(2).toolchain,
				cc: { path: "/usr/bin/gcc", version: "gcc 14.2.0" },
			},
		});
		expect(() => aggregateSegments([segment(1), compilerDrift])).toThrow(
			"toolchain drifted",
		);
	});

	test("aggregateSegments rejects segments recorded on a WritableStream-leaking Bun", () => {
		// Bun <=1.3.13 leaks one WritableStream per rejected writer.close();
		// a segment recorded there is not evidence regardless of its verdict.
		const leakyRuntime = segment(1, {
			toolchain: {
				bun: "1.3.13",
				rustc: "rustc 1.100.1",
				cc: { path: "/usr/bin/clang", version: "clang version 18.1.8" },
				cxx: { path: "/usr/bin/clang++", version: "clang version 18.1.8" },
			},
		});
		expect(() => aggregateSegments([leakyRuntime])).toThrow(
			/Bun 1\.3\.13.*requires Bun >= 1\.5\.0/,
		);
	});

	test("bunVersionAtLeast is strict and fails closed", () => {
		expect(bunVersionAtLeast("1.3.14", "1.3.14")).toBe(true);
		expect(bunVersionAtLeast("1.3.15", "1.3.14")).toBe(true);
		expect(bunVersionAtLeast("1.4.0", "1.3.14")).toBe(true);
		expect(bunVersionAtLeast("1.10.0", "1.3.14")).toBe(true);
		expect(bunVersionAtLeast("2.0.0", "1.3.14")).toBe(true);
		expect(bunVersionAtLeast("1.3.13", "1.3.14")).toBe(false);
		expect(bunVersionAtLeast("1.3.9", "1.3.14")).toBe(false);
		// Prereleases and malformed strings predate or obscure the fix: closed.
		expect(bunVersionAtLeast("1.3.14-canary.1", "1.3.14")).toBe(false);
		expect(bunVersionAtLeast("1.4.0-beta", "1.3.14")).toBe(false);
		expect(bunVersionAtLeast("x.3.14", "1.3.14")).toBe(false);
		expect(bunVersionAtLeast("1.3", "1.3.14")).toBe(false);
		expect(bunVersionAtLeast("", "1.3.14")).toBe(false);
	});

	test("soak runtime requires canonical safe triples on both sides", () => {
		const max = String(Number.MAX_SAFE_INTEGER);
		expect(
			bunVersionAtLeast(max + ".0.0", max + ".0.0"),
			"safe upper component",
		).toBe(true);
		for (const bad of [
			"1.3.14.canary",
			"1.3.14.",
			"1.3.14.0",
			"1.4",
			"1..14",
			"01.3.14",
			"1.03.14",
			"1.3.014",
			"1.3.14\n",
			"1.3.+14",
			"9007199254740992.0.0",
			"1.9007199254740992.0",
			"1.3.9007199254740992",
			"1.3." + "9".repeat(320),
		]) {
			expect(bunVersionAtLeast(bad, "0.0.0"), "invalid runtime " + bad).toBe(
				false,
			);
			expect(bunVersionAtLeast(max + ".0.0", bad), "invalid floor " + bad).toBe(
				false,
			);
		}
		for (const version of ["1.5.0.canary", 123, "1.4.5", "1.6.0", "2.0.0"]) {
			// Keep both segments identical so a toolchain drift rejection
			// cannot hide acceptance of a malformed runtime.
			const pair = [segment(1), segment(2)];
			for (const item of pair) {
				item.toolchain.bun = version as string;
				seal(item);
			}
			expect(
				() => aggregateSegments(pair),
				"invalid evidence runtime " + version,
			).toThrow("requires Bun >= 1.5.0");
		}
	});

	test("aggregateSegments requires independent evidence for every operation", () => {
		const base = segment(1);
		const check = (changed: SegmentArtifact) =>
			aggregateSegments([seal(changed), segment(2)]);
		for (const name of base.requiredOperationClasses) {
			expect(() =>
				check({
					...base,
					requiredOperationClasses: base.requiredOperationClasses.filter(
						(key) => key !== name,
					),
				}),
			).toThrow(`did not require the ${name} operation class`);
			for (const count of [
				undefined,
				0,
				-1,
				0.1,
				Number.MAX_SAFE_INTEGER + 1,
				"2",
			]) {
				expect(() =>
					check({
						...base,
						observedOperationCounts: {
							...base.observedOperationCounts,
							[name]: count,
						},
					} as SegmentArtifact),
				).toThrow(`missing required operation class ${name}`);
			}
		}
		expect(() => check({ ...base, requiredOperationClasses: [] })).toThrow(
			"did not require",
		);
		expect(() =>
			check({
				...base,
				requiredOperationClasses: [
					...base.requiredOperationClasses,
					"overload",
				],
			}),
		).toThrow("duplicate");
		expect(
			check({
				...base,
				requiredOperationClasses: [...base.requiredOperationClasses].reverse(),
			}).status,
		).toBe("pass");
	});

	test("checks each sample gauge independently before summarizing", () => {
		const base = segment(1);
		const check = (patch: Record<string, unknown>) => {
			const first = refreshTrend({
				...base,
				samples: base.samples.map((row, i) =>
					i === 1 ? { ...row, ...patch } : row,
				),
			});
			return aggregateSegments([
				first,
				segment(2, { previousFinalHash: first.finalStateHash }),
			]);
		};
		const counts = [
			"fd",
			"sockets",
			"sessions",
			"streams",
			"sessionTasks",
			"streamTasks",
			"queued",
		];
		const memory = ["rss", "heapUsedMb"];
		const optional = [
			"rawRssMb",
			"rssAnonMb",
			"vmSwapMb",
			"committedMb",
			"heapCapacityMb",
			"privateDirtyMb",
			"lazyFreeMb",
			"anonymousMb",
		];
		for (const key of [...counts, ...memory, ...optional, "objectCount"]) {
			const integer = counts.includes(key) || key === "objectCount";
			for (const value of [
				-1,
				NaN,
				Infinity,
				null,
				"0",
				...(integer ? [0.1, Number.MAX_SAFE_INTEGER + 1] : []),
				...(counts.includes(key) || memory.includes(key) ? [undefined] : []),
			]) {
				expect(() => check({ [key]: value })).toThrow("invalid sample." + key);
			}
			expect(check({ [key]: integer ? 0 : 0.25 }).status).toBe("pass");
		}
	});
	test("aggregateSegments validates each independent cleanup bound", () => {
		const base = segment(1);
		const tolerance = {
			fd: 4,
			sockets: 1,
			sessionsActive: 0,
			streamsActive: 0,
			sessionTasksActive: 1,
			streamTasksActive: 1,
			queuedBytesGlobal: 65536,
		};
		for (const key of Object.keys(tolerance) as (keyof typeof tolerance)[]) {
			const limit = base.baselineMetrics[key] + tolerance[key];
			const at = (value: number) => {
				const first = segment(1, {
					finalMetrics: { ...base.finalMetrics, [key]: value },
				});
				return aggregateSegments([
					first,
					segment(2, { previousFinalHash: first.finalStateHash }),
				]);
			};
			expect(at(limit).status, key).toBe("pass");
			expect(() => at(limit + 1), key).toThrow(
				"cleanup did not recover to baseline",
			);
		}
		for (const phase of ["baselineMetrics", "finalMetrics"] as const) {
			for (const key of [...Object.keys(tolerance), "heapUsedMb", "rssMb"]) {
				const values: unknown[] = [
					undefined,
					null,
					-1,
					"2",
					Number.NaN,
					Number.POSITIVE_INFINITY,
				];
				if (key in tolerance) values.push(0.5, Number.MAX_SAFE_INTEGER + 1);
				for (const value of values) {
					const changed = segment(1, {
						[phase]: { ...base[phase], [key]: value },
					});
					expect(() => aggregateSegments([changed, segment(2)])).toThrow(
						`invalid ${phase}.${key}`,
					);
				}
			}
		}
	});

	test("procfs skips disappearing descriptors and propagates other failures", () => {
		const root = mkdtempSync(join(tmpdir(), "soak-proc-"));
		tempRoots.push(root);
		writeFileSync(join(root, "1"), "");
		writeFileSync(join(root, "2"), "");
		expect(
			countProcSockets(root, (path) => {
				if (path.endsWith("1"))
					throw Object.assign(new Error("gone"), { code: "ENOENT" });
				return "socket:[123]";
			}),
		).toBe(1);
		expect(countProcSockets(root, () => "pipe:[45]")).toBe(0);
		expect(() =>
			countProcSockets(root, () => {
				throw Object.assign(new Error("denied"), { code: "EACCES" });
			}),
		).toThrow("denied");
		expect(() => countProcSockets(join(root, "gone"))).toThrow("ENOENT");
	});

	test("lsof requires successful complete output or a genuine empty socket selection", async () => {
		const spawn = (script: string) =>
			Bun.spawn([process.execPath, "-e", script], {
				stdout: "pipe",
				stderr: "pipe",
			});
		const report = 'console.log("COMMAND PID USER FD\\nbun 12 user 1u")';
		await expect(countLsof(spawn(report), false)).resolves.toBe(1);
		await expect(countLsof(spawn("process.exit(1)"), true)).resolves.toBe(0);
		await expect(countLsof(spawn("process.exit(1)"), false)).rejects.toThrow(
			"exit 1",
		);
		await expect(countLsof(spawn("process.exit(2)"), true)).rejects.toThrow(
			"exit 2",
		);
		await expect(
			countLsof(spawn(`${report};process.exit(1)`), true),
		).rejects.toThrow("exit 1");
		await expect(
			countLsof(spawn('console.error("failed");process.exit(1)'), true),
		).rejects.toThrow("failed");
		await expect(
			countLsof(spawn(`${report};console.error("partial")`), false),
		).rejects.toThrow("partial");
		await expect(countLsof(spawn("process.exit(0)"), true)).rejects.toThrow(
			"missing output",
		);
		await expect(
			countLsof(spawn('console.log("unexpected")'), false),
		).rejects.toThrow("invalid lsof output");
		const proc = spawn(
			'const fs=require("node:fs");fs.closeSync(1);fs.closeSync(2);setTimeout(()=>{},10000)',
		);
		await expect(countLsof(proc, false, 200)).rejects.toThrow("timed out");
		expect(proc.signalCode).not.toBeNull();
	}, 5000);

	test("soak lsof rejects malformed and partial process records", async () => {
		const count = (report: string) =>
			countLsof(
				Bun.spawn(
					[
						process.execPath,
						"-e",
						"process.stdout.write(" + JSON.stringify(report) + ")",
					],
					{
						stdout: "pipe",
						stderr: "pipe",
					},
				),
				false,
			);
		const header = "COMMAND PID USER FD\n";
		const row = "bun 12 user 1u\n";
		for (const [label, report] of [
			["truncated final line", header + row.trimEnd()],
			["wrong columns", "COMMAND PID FD USER\n" + row],
			["missing records", header],
			["partial row", header + row + "partial\n"],
			["missing descriptor", header + "bun 12 user\n"],
			["empty final row", header + row + "\n"],
			["invalid PID", header + "bun 12x user 1u\n"],
			["zero PID", header + "bun 0 user 1u\n"],
			["unsafe PID", header + "bun 9007199254740992 user 1u\n"],
			["mixed PIDs", header + row + "bun 13 user 2u\n"],
			["invalid descriptor", header + "bun 12 user unknown\n"],
		] as const) {
			await expect(count(report), label).rejects.toThrow("invalid lsof output");
		}
		const descriptors = [
			"cwd",
			"txt",
			"rtd",
			"mem",
			"0r",
			"1",
			"2w",
			"10uW",
			"12-R",
		];
		const body = descriptors
			.map((fd) => "bun 12 user " + fd + " REG file with spaces\n")
			.join("");
		await expect(
			count("COMMAND  PID USER   FD TYPE NAME\n" + body),
			"special and locked descriptors",
		).resolves.toBe(descriptors.length);
	});

	test.skipIf(process.platform !== "darwin")(
		"soak lsof accepts live Darwin descriptors",
		async () => {
			const proc = Bun.spawn(["lsof", "-nP", "-p", String(process.pid)], {
				stdout: "pipe",
				stderr: "pipe",
			});
			await expect(countLsof(proc, false, 3000)).resolves.toBeGreaterThan(0);
		},
		5000,
	);

	test("aggregate executable exits cleanly outside bun test", () => {
		const root = mkdtempSync(join(tmpdir(), "soak-executable-"));
		tempRoots.push(root);
		const output = join(root, "aggregate.json");
		const result = runAggregate(writeCampaign(join(root, "input")), output);

		expect(result.status).toBe(0);
		expect(result.stdout).toContain("soak-addon: aggregate PASS");
		expect(result.stderr).not.toContain("outside of the test runner");
	});

	test("R5E26 binds multiline compiler identities through the release proof", () => {
		const registry = JSON.parse(
			readFileSync(join(ROOT, "docs/release-claims.json"), "utf8"),
		) as { claims: RegisteredClaim[] };
		const claim = registry.claims.find((item) => item.id === "soak-24h");
		if (!claim) throw new Error("missing release claim");
		const start = 1700000000000;
		const stop = start + 86400000;
		const base = segment(1, { startedAtMs: start, durationSeconds: 86400 });
		const cc = "x86_64-linux-gnu-gcc-13 (Ubuntu 13.3.0) 13.3.0";
		const cxx = "Ubuntu clang version 18.1.8";
		const build = (tail: string) =>
			seal({
				...base,
				segmentCount: 1,
				durationSeconds: 86400,
				startedAtMs: start,
				endedAtMs: stop,
				mainLoad: {
					...base.mainLoad,
					startedAtMs: start,
					endedAtMs: stop,
					durationMs: 86400000,
				},
				runnerType: "self-hosted",
				toolchain: {
					...base.toolchain,
					cc: {
						path: "/usr/bin/x86_64-linux-gnu-gcc-13",
						version: cc + "\n" + tail,
					},
					cxx: {
						path: "/usr/bin/clang++",
						version: cxx + "\r\nTarget: x86_64-unknown-linux-gnu",
					},
				},
			});
		const original = build("Long compiler notice ".repeat(20));
		const full = original.toolchain.cc.version;
		const doc = aggregateSegments([original]);
		const verify = (value: unknown) =>
			validateClaimProof(claim, {
				producerKind: "github-actions",
				root: ROOT,
				commit: base.candidateCommit,
				members: [
					{
						name: "soak-aggregate-24h.json",
						data: new TextEncoder().encode(JSON.stringify(value)),
					},
				],
			});
		expect(original.toolchain.cc.version).toBe(full);
		expect(
			doc.toolchain.cc.version,
			"public compiler identity is one line",
		).toBe(cc);
		expect(
			doc.toolchain.cxx.version,
			"public CXX identity excludes private suffix",
		).toBe(cxx);
		expect(doc.toolchain.cc.versionSha256, "full compiler version digest").toBe(
			createHash("sha256").update(full).digest("hex"),
		);
		expect(doc.toolchain.cxx.versionSha256, "full CXX version digest").toBe(
			createHash("sha256").update(original.toolchain.cxx.version).digest("hex"),
		);
		expect(verify(doc)).toEqual([]);
		const rerun = aggregateSegments([structuredClone(original)]);
		expect(rerun.aggregateHash).toBe(doc.aggregateHash);
		const changed = aggregateSegments([build("different target")]);
		expect(changed.toolchain.cc.version).toBe(cc);
		expect(changed.aggregateHash).not.toBe(doc.aggregateHash);
		expect(verify({ ...changed, aggregateHash: doc.aggregateHash })).toEqual([
			"aggregate hash mismatch",
		]);
		expect(
			verify({
				...doc,
				toolchain: {
					...doc.toolchain,
					cc: { ...doc.toolchain.cc, version: full },
				},
			}).join(" "),
		).toContain("longer than 200");
		expect(
			verify({
				...doc,
				toolchain: {
					...doc.toolchain,
					cxx: {
						...doc.toolchain.cxx,
						version: original.toolchain.cxx.version,
					},
				},
			}).join(" "),
		).toContain("non-printable characters");
		expect(
			verify({
				...doc,
				toolchain: {
					...doc.toolchain,
					cc: { ...doc.toolchain.cc, versionSha256: "invalid" },
				},
			}).join(" "),
		).toContain("64 lowercase hex characters");
		const dirty = aggregateSegments([
			seal({ ...original, source: { ...original.source, dirty: true } }),
		]);
		expect(verify(dirty)).toEqual(["aggregate source tree is dirty"]);
	});

	test("aggregate hash is independent of input directory and source filenames", () => {
		const root = mkdtempSync(join(tmpdir(), "soak-paths-"));
		tempRoots.push(root);
		const left = writeCampaign(join(root, "left", "nested"));
		const right = join(root, "right");
		mkdirSync(right, { recursive: true });
		writeFileSync(join(right, "z.json"), JSON.stringify(segment(1)), "utf8");
		writeFileSync(join(right, "a.json"), JSON.stringify(segment(2)), "utf8");
		const leftOut = join(root, "left-aggregate.json");
		const rightOut = join(root, "right-aggregate.json");

		const leftResult = runAggregate(left, leftOut);
		const rightResult = runAggregate(right, rightOut);
		expect(leftResult.status).toBe(0);
		expect(rightResult.status).toBe(0);
		const leftAggregate = JSON.parse(readFileSync(leftOut, "utf8"));
		const rightAggregate = JSON.parse(readFileSync(rightOut, "utf8"));
		expect(leftAggregate.aggregateHash).toMatch(/^[a-f0-9]{64}$/);
		expect(leftAggregate.aggregateHash).toBe(rightAggregate.aggregateHash);
		expect(
			leftAggregate.segments.map((item: { file: string }) => item.file),
		).toEqual(["soak-segment-01-of-02.json", "soak-segment-02-of-02.json"]);
	});

	test("soak subprocess deadline is distinct from a normal validator refusal", () => {
		const refusal = runBounded(process.execPath, ["-e", "process.exit(1)"]);
		expect(refusal.status).toBe(1);
		expect(
			() =>
				runBounded(
					process.execPath,
					[
						"-e",
						'process.on("SIGTERM",()=>{});setTimeout(()=>process.exit(1),1500)',
					],
					process.env,
					400,
				),
			"deadline must throw ETIMEDOUT",
		).toThrow(/ETIMEDOUT/);
		if (process.platform !== "win32") {
			const dir = mkdtempSync(join(tmpdir(), "validator-signal-"));
			tempRoots.push(dir);
			const startup = join(dir, "startup.sh");
			writeFileSync(startup, 'kill -KILL "$$"\n');
			expect(
				() => runValidator({ BASH_ENV: startup }),
				"signals must not count as refusal",
			).toThrow("terminated by SIGKILL");
		}
	});

	test("load drain bounds both pipe cancellation promises", () => {
		// Simulate an exited child with inherited pipe writers. One source
		// acknowledges cancellation, the other leaves its cancel promise pending.
		const probe = [
			`import { runLoadClient } from ${JSON.stringify(HARNESS)};`,
			"const cancelled = [];",
			"const pipe = name => new ReadableStream({ cancel() { cancelled.push(name); if(name === 'stderr') return new Promise(() => {}); } });",
			"Bun.spawn = () => ({ exited: Promise.resolve(0), stdout:pipe('stdout'), stderr:pipe('stderr') });",
			'const result=await Promise.race([runLoadClient("pipes", [], 100), Bun.sleep(750).then(()=>null)]);',
			"console.log(JSON.stringify({ cancelled:cancelled.sort(), result }));",
		].join("\n");
		const child = runBounded(
			process.execPath,
			["-e", probe],
			{ ...process.env, SOAK_CHILD_OUTPUT_DRAIN_MS: "30" },
			2000,
		);
		expect(child.status, child.stderr).toBe(0);
		const observed = JSON.parse(child.stdout.trim().split("\n").at(-1) ?? "{}");
		expect(observed.cancelled, "cancel both unfinished captures").toEqual([
			"stderr",
			"stdout",
		]);
		expect(
			observed.result,
			"cancel promise must not hold up the load summary",
		).toMatchObject({
			exitCode: 0,
			timedOut: false,
			passLineSeen: false,
			stdout: "[stdout drain deadline exceeded]",
			stderr: "[stderr drain deadline exceeded]",
		});
	});

	test("timed-out load clients are hard-killed and output draining stays bounded", () => {
		const stubbornChild = [
			'process.on("SIGTERM", () => process.stderr.write("term-seen\\n"));',
			'process.stdout.write("child-ready\\n");',
			"setTimeout(() => process.exit(0), 10_000);",
		].join("");
		// Observe the actual child independently of the summary. Only intercept
		// spawn in this isolated probe, never in the test runner.
		const probe = [
			`import { runLoadClient } from ${JSON.stringify(HARNESS)};`,
			"const spawn = Bun.spawn; let child;",
			"Bun.spawn = (...args) => child = spawn(...args);",
			"try {",
			`const result = await runLoadClient("kill-probe", [process.execPath, "-e", ${JSON.stringify(stubbornChild)}], 500);`,
			'const reaped = await Promise.race([child.exited, Promise.resolve("still running")]);',
			"console.log(JSON.stringify({timedOut:result.timedOut,stdout:result.stdout,stderr:result.stderr,exitCode:result.exitCode,reaped,signal:child.signalCode}));",
			'} finally { if (child && child.exitCode === null && !child.signalCode) child.kill("SIGKILL"); }',
		].join("\n");
		const result = runBounded(
			process.execPath,
			["-e", probe],
			{
				...process.env,
				SOAK_CHILD_EXIT_GRACE_MS: "200",
				SOAK_CHILD_OUTPUT_DRAIN_MS: "150",
			},
			2000,
		);
		expect(result.status, result.stderr).toBe(0);
		const observed = JSON.parse(
			result.stdout.trim().split("\n").at(-1) ?? "{}",
		);

		expect(observed.timedOut, "deadline reported by load runner").toBe(true);
		expect(
			observed.reaped,
			"load runner must reap before returning",
		).toBeNumber();
		expect(observed.stdout, "load client reached signal handler setup").toBe(
			"child-ready\n",
		);
		expect(observed.exitCode, "report actual reaped status").toBe(
			observed.reaped,
		);
		if (process.platform !== "win32") {
			expect(
				observed.stderr,
				"graceful termination attempted before escalation",
			).toBe("term-seen\n");
			expect(observed.signal, "hard kill after ignored SIGTERM").toBe(
				"SIGKILL",
			);
		}
	}, 5000);

	test("bounded process stdout reads kill stubborn children on timeout", async () => {
		const root = mkdtempSync(join(tmpdir(), "soak-stubborn-"));
		tempRoots.push(root);
		const ready = join(root, "ready");
		const stubbornChild = [
			'process.on("SIGTERM", () => {});',
			`require("node:fs").writeFileSync(${JSON.stringify(ready)},"ready");`,
			"setTimeout(() => process.exit(0), 10_000);",
		].join("");
		const { readProcessTextBounded } = await import("./soak-addon.ts");
		const proc = Bun.spawn([process.execPath, "-e", stubbornChild], {
			stdout: "pipe",
			stderr: "ignore",
		});
		try {
			const deadline = performance.now() + 2000;
			while (!existsSync(ready) && performance.now() < deadline)
				await Bun.sleep(10);
			expect(existsSync(ready), "stdout probe installed SIGTERM handler").toBe(
				true,
			);
			await expect(
				readProcessTextBounded("stubborn-probe", proc, 250),
			).rejects.toThrow("stubborn-probe timed out after 250ms");
			expect(
				await Promise.race([proc.exited, Promise.resolve("live")]),
				"stdout timeout must reap before rejecting",
			).toBeNumber();
			if (process.platform !== "win32")
				expect(proc.signalCode, "stdout timeout hard kill").toBe("SIGKILL");
		} finally {
			if (proc.exitCode === null && !proc.signalCode) proc.kill("SIGKILL");
			await Promise.race([proc.exited, Bun.sleep(1000)]);
		}
	}, 5000);
});

type SoakStep = {
	"continue-on-error"?: boolean | string;
	name?: string;
	uses?: string;
	with?: Record<string, string>;
	env?: Record<string, string>;
	run?: string;
	if?: string;
	"timeout-minutes"?: string;
};

describe("hosted soak orchestration policy", () => {
	const workflow = Bun.YAML.parse(readFileSync(WORKFLOW, "utf8")) as {
		jobs: { soak: { steps: SoakStep[]; "timeout-minutes": string } };
	};
	const job = workflow.jobs.soak;
	const steps = job.steps;
	const named = (name: string) => {
		const step = steps.find((item) => item.name === name);
		if (!step) throw new Error(`missing workflow step ${name}`);
		return step;
	};
	const campaign = named("Validate campaign inputs");
	const soak = steps.find((step) => step.name?.startsWith("Soak ("));
	const aggregateStep = named("Aggregate the complete campaign");
	const validate = named("Validate segment evidence contract");
	const capacity = named("Profile runner capacity");
	function workspace() {
		const root = mkdtempSync(join(tmpdir(), "soak-step-"));
		tempRoots.push(root);
		mkdirSync(join(root, "tools/load"), { recursive: true });
		return root;
	}
	test("dispatch binds campaign and aggregate inputs on the consuming steps", () => {
		expect(campaign.env?.WORKFLOW_REF, "campaign workflow ref binding").toBe(
			gh("github.ref"),
		);
		expect(campaign.env?.WORKFLOW_SHA, "campaign workflow SHA binding").toBe(
			gh("github.sha"),
		);
		expect(
			aggregateStep.env?.WEBTRANSPORT_DATAGRAM_BATCH,
			"aggregate batch binding",
		).toBe(gh("github.event.inputs.datagram_batch"));
		expect(
			aggregateStep.env?.SOAK_RSS_CEIL_MB,
			"aggregate memory binding",
		).toBe(gh("github.event.inputs.rss_ceiling_mb"));
		expect(capacity.env?.CANDIDATE_REF, "profile candidate binding").toBe(
			gh("github.event.inputs.candidate_ref"),
		);
		expect(
			validate["continue-on-error"] ?? false,
			"segment verifier is blocking",
		).toBe(false);
		expect(validate.if).toBeUndefined();
	});
	test.skipIf(process.platform === "win32")(
		"campaign step propagates missing candidate rejection",
		() => {
			const child = runBounded("bash", ["-ec", campaign.run ?? ""], {
				...process.env,
				CANDIDATE_COMMIT: "",
			});
			expect(child.status, "missing candidate must stop setup").toBe(1);
			expect(child.stderr).toContain("CANDIDATE_COMMIT is required");
		},
	);
	test.skipIf(process.platform === "win32")(
		"aggregate shell invokes the campaign collector and propagates failure",
		() => {
			const root = workspace();
			const result = runBounded(
				"bash",
				[
					"-ec",
					[
						'bun() { printf "%s\\n" "$SOAK_AGGREGATE_OUT" "$@"; return 35; }',
						aggregateStep.run,
					].join("\n"),
				],
				{ ...process.env, GITHUB_WORKSPACE: root, INPUT_DURATION_HOURS: "24" },
			);
			expect(result.status, "collector failure must stop aggregation").toBe(35);
			expect(result.stdout.trim().split("\n")).toEqual([
				join(root, ".release-evidence/soak-aggregate-24h.json"),
				"tools/load/soak-addon.ts",
				"aggregate",
				join(root, "tools/load/aggregate-input"),
			]);
		},
	);
	test.skipIf(process.platform === "win32" || !Bun.which("jq"))(
		"segment shell reaches the verifier only after operation checks",
		() => {
			const root = workspace();
			const path = join(root, "tools/load/soak-artifacts-seg-01.json");
			const verify = () =>
				runBounded(
					"bash",
					[
						"-ec",
						[
							'bun() { printf "%s\\n" "$@" >&2; return 37; }',
							validate.run,
						].join("\n"),
					],
					{ ...process.env, GITHUB_WORKSPACE: root },
				);
			const fixture = segment(1);
			writeFileSync(path, JSON.stringify(fixture));
			const result = verify();
			expect(
				result.status,
				"segment rejection must stop upload qualification",
			).toBe(37);
			expect(result.stderr.trim().split("\n")).toEqual([
				"tools/load/soak-addon.ts",
				"verify-segment",
				path,
			]);
			writeFileSync(
				path,
				JSON.stringify({
					...fixture,
					observedOperationCounts: {
						...fixture.observedOperationCounts,
						"uni-echo": 0,
					},
				}),
			);
			const bad = verify();
			expect(bad.status).toBe(1);
			expect(bad.stderr).toBe("");
		},
	);
	test.skipIf(process.platform === "win32")(
		"soak executable receives only the shipped delivery settings",
		() => {
			const root = workspace();
			for (const tool of ["env", "true"])
				symlinkSync(join("/usr/bin", tool), join(root, tool));
			// Isolate PATH so this can never launch the real workload.
			writeFileSync(
				join(root, "bun"),
				[
					"#!/bin/bash",
					`printf "%s\\n" "$@" "$SOAK_DURATION" "$WEBTRANSPORT_DATAGRAM_BATCH" "$SOAK_RSS_CEIL_MB" "\${WEBTRANSPORT_PAYLOAD_DELIVERY-unset}" "\${WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS-unset}"`,
				].join("\n"),
				{ mode: 0o755 },
			);
			const child = runBounded(
				"/bin/bash",
				[
					"-ec",
					['git() { echo "$INPUT_CANDIDATE_COMMIT"; }', soak?.run].join("\n"),
				],
				{
					PATH: root,
					GITHUB_WORKSPACE: root,
					INPUT_DURATION_HOURS: "2",
					INPUT_RUNNER_TYPE: "self-hosted",
					INPUT_SEGMENT_COUNT: "1",
					INPUT_SEGMENT_INDEX: "1",
					INPUT_CANDIDATE_COMMIT: H7_SHA,
					INPUT_CANDIDATE_REF: H7_REF,
					INPUT_DATAGRAM_BATCH: "64",
					INPUT_RSS_CEILING_MB: "1750",
					WEBTRANSPORT_PAYLOAD_DELIVERY: "inherited",
					WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS: "inherited",
				},
			);
			expect(child.status, child.stderr).toBe(0);
			expect(
				child.stdout.trim().split("\n").slice(-6),
				"delivery overrides must be absent at workload entry",
			).toEqual([
				"tools/load/soak-addon.ts",
				"7200",
				"64",
				"1750",
				"unset",
				"unset",
			]);
		},
	);
	test.skipIf(process.platform === "win32")(
		"H7 shell enforces exact tag and fixed workload at hardware boundaries",
		() => {
			function profile(ref: string, cpus: number, kib: number) {
				const root = workspace();
				const file = join(root, "env");
				const result = runBounded(
					"bash",
					[
						"-ec",
						[
							'nproc() { echo "$TEST_CPUS"; }',
							'df() { printf "header\\na b c 42G\\n"; }',
							'awk() { if [[ "$2" == /proc/meminfo ]]; then echo "$TEST_KIB"; else command awk "$@"; fi; }',
							capacity.run,
						].join("\n"),
					],
					{
						...process.env,
						GITHUB_WORKSPACE: root,
						GITHUB_ENV: file,
						WORKFLOW_REF: ref,
						CANDIDATE_REF: ref,
						RUNNER_MODE_INPUT: "dedicated",
						TEST_CPUS: String(cpus),
						TEST_KIB: String(kib),
					},
				);
				return {
					...result,
					exports: existsSync(file)
						? readFileSync(file, "utf8").trim().split("\n")
						: [],
				};
			}
			const fixed = profile(H7_REF, 5, 8388608);
			expect(fixed.status, fixed.stderr).toBe(0);
			expect(
				fixed.exports.filter((line) => line.startsWith("SOAK_")),
				"H7 fixed load exports",
			).toEqual([
				"SOAK_PROFILE=h7-fixed-large",
				"SOAK_SESSIONS=500",
				"SOAK_DATAGRAMS_PER_SEC=500",
				"SOAK_STREAMS_PER_SEC=5",
			]);
			for (const [cores, kib] of [
				[5, 8388607],
				[4, 8388608],
			] as const) {
				const low = profile(H7_REF, cores, kib);
				expect(
					low.status,
					`H7 rejects undersized runner ${cores} CPUs ${kib} KiB`,
				).toBe(1);
				expect(low.stdout).toContain("must not be downscaled");
				expect(low.exports).toEqual([]);
			}
			const suffix = profile(`${H7_REF}x`, 4, 8388608);
			expect(suffix.status, "suffix excludes fixed profile").toBe(0);
			expect(suffix.exports).toContain("SOAK_PROFILE=medium");
		},
	);
	test("pins actions and exact release toolchains", () => {
		const actions = steps.filter((step) => step.uses);
		for (const action of actions) expect(action.uses).toMatch(/@[0-9a-f]{40}$/);
		for (const [action, key, value] of [
			["dtolnay/rust-toolchain", "toolchain", "1.100.1"],
			["actions/setup-node", "node-version", "22.23.1"],
			["oven-sh/setup-bun", "bun-version", "1.5.0"],
		] as const) {
			const matching = actions.filter((step) =>
				step.uses?.startsWith(`${action}@`),
			);
			expect(matching).toHaveLength(1);
			expect(matching[0]?.with?.[key], action).toBe(value);
		}
	});

	test.skipIf(
		process.platform === "win32" || !Bun.which("jq") || !Bun.which("sha256sum"),
	)("R5E23 runs predecessor handoff against offline segment artifacts", () => {
		const run = named("Resolve previous segment artifact automatically").run;
		const fixture = segment(1, {
			segmentCount: 5,
			durationSeconds: 17280,
			continuityTokenDigest: createHash("sha256")
				.update("sample")
				.digest("hex"),
		});
		const replay = (record: SegmentArtifact, duplicate = false) => {
			const root = mkdtempSync(join(tmpdir(), "handoff-"));
			tempRoots.push(root);
			writeFileSync(join(root, "record.json"), JSON.stringify(record));
			const envFile = join(root, "env");
			writeFileSync(envFile, "");
			const result = spawnSync(
				"bash",
				[
					"-c",
					`
   gh() {
    if [[ "$*" == *--paginate* ]]; then
      printf '{"artifacts":[{"id":7,"name":"soak-segment-24h-%s-seg01of05","expired":false}]}' "$CANDIDATE_COMMIT"
    elif [[ "$*" != *artifacts/7/zip* ]]; then return 1; fi
   }
   unzip() {
    cp "$RUNNER_TEMP/record.json" "$4/soak-artifacts-seg-01.json"
    if [[ "$EXTRA" == yes ]]; then cp "$RUNNER_TEMP/record.json" "$4/soak-artifacts-seg-other.json"; fi
   }
   ${run}
  `,
				],
				{
					cwd: ROOT,
					encoding: "utf8",
					timeout: 5000,
					killSignal: "SIGKILL",
					env: {
						...process.env,
						RUNNER_TEMP: root,
						GITHUB_REPOSITORY: "offline/test",
						GITHUB_ENV: envFile,
						CANDIDATE_COMMIT: fixture.candidateCommit,
						CAMPAIGN_SEED: fixture.seed,
						CONTINUITY_TOKEN: "sample",
						DURATION_HOURS: "24",
						SEGMENT_INDEX: "2",
						SEGMENT_COUNT: "5",
						EXTRA: duplicate ? "yes" : "no",
					},
				},
			);
			return {
				status: result.status,
				env: readFileSync(envFile, "utf8"),
				log: result.stdout + result.stderr,
			};
		};
		const valid = replay(fixture);
		expect(valid.status, valid.log).toBe(0);
		expect(valid.env).toBe(`PREVIOUS_FINAL_HASH=${fixture.finalStateHash}\n`);
		const stale = replay(
			resealEnvelope({ ...fixture, finalStateHash: "0".repeat(64) }),
		);
		expect(stale.status, "rejected unverified predecessor").toBe(1);
		expect(stale.log).toContain("final state hash mismatch");
		expect(stale.env).toBe("");
		const duplicate = replay(fixture, true);
		expect(duplicate.status, "rejected duplicate predecessor").toBe(1);
		expect(duplicate.log).toContain("must contain exactly one segment JSON");
		expect(duplicate.env).toBe("");
		const unexpected = replay(
			seal({ ...fixture, previousFinalHash: "c".repeat(64) }),
		);
		expect(unexpected.status, "rejected invalid first predecessor").toBe(1);
		expect(unexpected.log).toContain("invalid segment predecessor");
		expect(unexpected.env).toBe("");
		const truncated = replay(
			seal({
				...fixture,
				mainLoad: {
					...fixture.mainLoad,
					endedAtMs: fixture.mainLoad.startedAtMs + 1000,
					durationMs: 1000,
				},
			}),
		);
		expect(
			truncated.status,
			"reject truncated predecessor despite nominal duration",
		).toBe(1);
		expect(truncated.log).toContain("main load shorter than declared");
		expect(truncated.env).toBe("");
		// A shorter segment must pass standalone validation. Changing only
		// the declared duration would also invalidate the child transcript.
		const shorter = segment(1, {
			segmentCount: 5,
			durationSeconds: 14400,
			continuityTokenDigest: fixture.continuityTokenDigest,
		});
		const dir = mkdtempSync(join(tmpdir(), "short-valid-"));
		tempRoots.push(dir);
		const path = join(dir, "segment.json");
		writeFileSync(path, JSON.stringify(shorter));
		const verified = spawnSync(
			"bun",
			["tools/load/soak-addon.ts", "verify-segment", path],
			{
				cwd: ROOT,
				encoding: "utf8",
				timeout: 5000,
				killSignal: "SIGKILL",
			},
		);
		expect(verified.status, verified.stderr).toBe(0);
		expect(verified.stdout.trim()).toBe(shorter.finalStateHash);
		const short = replay(shorter);
		expect(short.status, "rejected under-duration predecessor").toBe(1);
		expect(short.env).toBe("");
	});

	test("downloads the prior artifact chain and makes aggregation mandatory", () => {
		const workflow = readFileSync(WORKFLOW, "utf8");
		const previous = named("Resolve previous segment artifact automatically");
		const download = named("Download prior campaign segment artifacts");
		const aggregate = named("Aggregate the complete campaign");
		const last =
			"github.event.inputs.segment_index == github.event.inputs.segment_count";
		expect(download.if).toBe(
			`${last} && github.event.inputs.segment_index != '1'`,
		);
		expect(aggregate.if).toBe(last);
		expect(steps.indexOf(download)).toBeLessThan(steps.indexOf(aggregate));
		expect(aggregate.run).toMatch(
			/^\s*bun tools\/load\/soak-addon\.ts aggregate /m,
		);
		for (const step of [previous, download]) {
			expect(step.run).toContain("/actions/artifacts");
			expect(step.run).toContain("jq -rs --arg name");
			expect(step.run).not.toContain("head -n1");
		}
		expect(workflow).not.toContain("Aggregate skipped");
		expect(workflow).not.toContain("previous_final_hash:");
		expect(workflow).not.toContain("1 for 1h/self-hosted");
	});

	test("caps each job and soak step near one hosted segment", () => {
		const workflow = readFileSync(WORKFLOW, "utf8");
		expect(job["timeout-minutes"]).toContain(
			"github.event.inputs.runner_type == 'github-hosted' && 330 || (github.event.inputs.segment_count == '1' && github.event.inputs.duration_hours == '72' && 4380 || github.event.inputs.segment_count == '1' && github.event.inputs.duration_hours == '24' && 1500 || 390)",
		);
		expect(soak?.["timeout-minutes"]).toContain(
			"github.event.inputs.runner_type == 'github-hosted' && 300 || (github.event.inputs.segment_count == '1' && github.event.inputs.duration_hours == '72' && 4350 || github.event.inputs.segment_count == '1' && github.event.inputs.duration_hours == '24' && 1470 || 365)",
		);
		// Segment policy moved into the input validator when runner_mode was
		// added; the combos are asserted there, mode-explicitly.

		for (const combo of [
			"github-hosted:shared:24:5",
			"github-hosted:dedicated:24:5",
			"github-hosted:shared:72:15",
			"github-hosted:dedicated:72:15",
			"self-hosted:shared:24:1",
			"self-hosted:dedicated:24:1",
			"self-hosted:shared:72:1",
			"self-hosted:dedicated:72:1",
		]) {
			const [RUNNER_TYPE, RUNNER_MODE, DURATION_HOURS, SEGMENT_COUNT] =
				combo.split(":");
			const env = { RUNNER_TYPE, RUNNER_MODE, DURATION_HOURS, SEGMENT_COUNT };
			expect(runValidator(env).status, combo).toBe(0);
			expect(
				runValidator({
					...env,
					SEGMENT_COUNT: SEGMENT_COUNT === "1" ? "5" : "1",
				}).status,
				combo,
			).toBe(1);
		}
		expect(workflow).not.toContain("44640");
	});

	test("permits one-run self-hosted long soaks while retaining hosted segmentation", () => {
		const workflow = readFileSync(WORKFLOW, "utf8");
		const validator = readFileSync(VALIDATOR, "utf8");
		expect(validator).toContain('"self-hosted:shared:24:1"');
		expect(validator).toContain('"self-hosted:dedicated:72:1"');
		expect(validator).toContain('"github-hosted:shared:24:5"');
		expect(validator).toContain('"github-hosted:dedicated:72:15"');
		expect(workflow).toContain(
			"24h/72h github-hosted campaigns must use bounded multi-job segments",
		);
		expect(workflow).toContain(
			"automatic predecessor resolution did not provide previousFinalHash",
		);
	});

	test("validates structured segment evidence before upload", () => {
		const validate = named("Validate segment evidence contract");
		expect(steps.indexOf(validate)).toBeLessThan(
			steps.indexOf(named("Upload current segment artifact")),
		);
		expect(validate.if).toBeUndefined();
		expect(validate.run).toContain(".requiredOperationClasses |");
		for (const name of [
			"datagram-echo",
			"uni-echo",
			"bidi-echo",
			"stream-reset",
			"stop-sending",
		]) {
			expect(validate.run).toContain(`.observedOperationCounts."${name}" > 0`);
		}
		for (const phase of ["baselineMetrics", "finalMetrics"]) {
			for (const field of ["heapUsedMb", "sockets"])
				expect(validate.run).toContain(`.${phase}.${field} >= 0`);
		}
	});

	test("a dispatched RSS ceiling may tighten the load-proportional default but never loosen it", () => {
		// The H7 end: at the fixed 500-session profile the preregistered 1750 and
		// the harness default are the same number, so H7 keeps exactly 1750 and
		// verify-h7-hosted's thresholds.rssCeilMb equality is untouched.
		expect(loadProportionalRssCeilMb(500)).toBe(1750);
		expect(resolveRssCeilMb("1750", 500)).toBe(1750);

		// The other end: a routine shared large 1h lane runs 250 sessions, whose
		// default ceiling is 1024. Propagating the H7 input to every lane must not
		// hand it a 1750 ceiling it never had.
		expect(loadProportionalRssCeilMb(250)).toBe(1024);
		expect(resolveRssCeilMb("1750", 250)).toBe(1024);

		// Tightening is still honored, and an absent request is the plain default.
		expect(resolveRssCeilMb("512", 500)).toBe(512);
		expect(resolveRssCeilMb(undefined, 250)).toBe(1024);
		expect(resolveRssCeilMb("", 250)).toBe(1024);

		// The small-profile floor still applies, and a garbage or non-positive
		// knob aborts instead of silently disabling the guard it configures.
		expect(loadProportionalRssCeilMb(50)).toBe(1024);
		expect(() => resolveRssCeilMb("nonsense", 500)).toThrow(/positive number/);
		expect(() => resolveRssCeilMb("0", 500)).toThrow(/positive number/);
		expect(() => resolveRssCeilMb("-1", 500)).toThrow(/positive number/);
	});

	test("bounds the datagram batch and RSS ceiling inputs", () => {
		expect(runValidator().status).toBe(0);
		for (const batch of ["0", "256"]) {
			expect(runValidator({ DATAGRAM_BATCH: batch }).status, batch).toBe(0);
		}
		for (const batch of ["", "-1", "257", "1.5", "064x", "+1"]) {
			expect(runValidator({ DATAGRAM_BATCH: batch }).status, batch).toBe(1);
		}
		expect(runValidator({ DATAGRAM_BATCH: undefined }).status).toBe(1);
		expect(runValidator({ RSS_CEILING_MB: "1" }).status).toBe(0);
		for (const ceiling of ["", "0", "-1", "1.5"]) {
			expect(runValidator({ RSS_CEILING_MB: ceiling }).status, ceiling).toBe(1);
		}
		expect(runValidator({ RSS_CEILING_MB: undefined }).status).toBe(1);
	});

	test("declares and threads the new knobs through the validator and soak env", () => {
		const workflow = readFileSync(WORKFLOW, "utf8");
		expect(workflow).toContain("datagram_batch:");
		expect(workflow).toContain("rss_ceiling_mb:");
		expect(workflow).toContain(
			`DATAGRAM_BATCH: ${gh("github.event.inputs.datagram_batch")}`,
		);
		expect(workflow).toContain(
			`RSS_CEILING_MB: ${gh("github.event.inputs.rss_ceiling_mb")}`,
		);
		expect(workflow).toContain(
			`COMMITTED_ABORT_MB: ${gh("github.event.inputs.committed_abort_mb")}`,
		);
		expect(workflow).toContain(`WORKFLOW_REF: ${gh("github.ref")}`);
		expect(workflow).toContain(`WORKFLOW_SHA: ${gh("github.sha")}`);
		expect(workflow).toContain(
			"WEBTRANSPORT_DATAGRAM_BATCH=$INPUT_DATAGRAM_BATCH",
		);
		expect(workflow).toContain("SOAK_RSS_CEIL_MB=$INPUT_RSS_CEILING_MB");
		expect(workflow).toContain(
			`WEBTRANSPORT_DATAGRAM_BATCH: ${gh("github.event.inputs.datagram_batch")}`,
		);
		expect(workflow).toContain(
			`SOAK_RSS_CEIL_MB: ${gh("github.event.inputs.rss_ceiling_mb")}`,
		);
		// The runner must not be able to inject the diagnostic escape hatches
		// into a 2-hour product run.
		expect(workflow).toContain(
			"env -u WEBTRANSPORT_PAYLOAD_DELIVERY -u WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS \\",
		);
		expect(workflow).toContain(
			`run-name: soak-long-${gh("inputs.campaign_seed")}`,
		);
		// The validator computes the checked-out HEAD itself. The workflow may
		// only ever STRIP the seam, never assign it.
		expect(workflow).toContain(
			"env -u ACTUAL_HEAD bash scripts/validate-soak-inputs.sh",
		);
		expect(workflow).not.toMatch(/ACTUAL_HEAD\s*[:=]/);
	});

	test("validates campaign inputs before any toolchain setup", () => {
		const validateAt = steps.indexOf(campaign);
		const checkoutAt = steps.findIndex((step) =>
			step.uses?.startsWith("actions/checkout@"),
		);
		expect(checkoutAt).toBeGreaterThanOrEqual(0);
		expect(validateAt).toBeGreaterThan(checkoutAt);
		expect(campaign.if).toBeUndefined();
		expect(campaign.run).toMatch(
			/^env -u ACTUAL_HEAD bash scripts\/validate-soak-inputs\.sh$/m,
		);
		for (const key of [
			"DATAGRAM_BATCH",
			"RSS_CEILING_MB",
			"COMMITTED_ABORT_MB",
			"CANDIDATE_REF",
		]) {
			expect(campaign.env?.[key]).toBe(
				gh(`github.event.inputs.${key.toLowerCase()}`),
			);
		}
		for (const key of ["DATAGRAM_BATCH", "RSS_CEILING_MB"]) {
			expect(soak?.env?.[`INPUT_${key}`]).toBe(
				gh(`github.event.inputs.${key.toLowerCase()}`),
			);
		}
		for (const action of [
			"dtolnay/rust-toolchain@",
			"actions/setup-node@",
			"oven-sh/setup-bun@",
		]) {
			expect(
				steps.findIndex((step) => step.uses?.startsWith(action)),
				action,
			).toBeGreaterThan(validateAt);
		}
		expect(steps.indexOf(named("Install deps"))).toBeGreaterThan(validateAt);
	});

	test("H7 dispatch rejects heap debugging independently of ordinary campaigns", () => {
		expect(
			runValidator({ HEAP_DEBUG: "1" }).status,
			"ordinary heap diagnostic",
		).toBe(0);
		expect(
			runH7Validator({ HEAP_DEBUG: "0" }).status,
			"H7 production mode",
		).toBe(0);
		const refused = runH7Validator({ HEAP_DEBUG: "1" });
		expect(refused.status, "H7 heap override must fail").toBe(1);
		expect(refused.stdout, "H7 heap refusal cause").toContain(
			"h7 runs require heap_debug=0",
		);
	});

	test("pins the hosted H7 lane and refuses to downscale it", () => {
		expect(runH7Validator().status).toBe(0);
		for (const [key, value] of [
			["WORKFLOW_REF", "refs/heads/main"],
			["WORKFLOW_SHA", "b".repeat(40)],
			["ACTUAL_HEAD", "c".repeat(40)],
			["CANDIDATE_REF", `refs/tags/h7-batch-delivery-${"d".repeat(40)}`],
			["DURATION_HOURS", "1"],
			["RUNNER_TYPE", "github-hosted"],
			["RUNNER_MODE", "shared"],
			["DATAGRAM_BATCH", "32"],
			["RSS_CEILING_MB", "1024"],
			["COMMITTED_ABORT_MB", "1500"],
			// Rejected by the earlier index-within-count rule rather than by the
			// H7 tuple itself; the tuple arm is defense in depth.
			["SEGMENT_INDEX", "2"],
		] as const) {
			expect(runH7Validator({ [key]: value }).status, key).toBe(1);
		}

		const workflow = readFileSync(WORKFLOW, "utf8");
		// The seam must be stripped before the validator runs: a dispatch cannot
		// set ACTUAL_HEAD, but a self-hosted runner's environment could.
		expect(workflow).toContain(
			"env -u ACTUAL_HEAD bash scripts/validate-soak-inputs.sh",
		);
		expect(workflow).toContain("h7-batch-delivery-[0-9a-f]{40}");
		expect(workflow).toContain('PROFILE="h7-fixed-large"');
		expect(workflow).toContain("H7 hosted lane requires >= 5 CPUs");
		expect(workflow).toContain(
			`CANDIDATE_REF: ${gh("github.event.inputs.candidate_ref")}`,
		);
	});
});

describe("h7 hosted evidence contract", () => {
	test("accepts a complete hosted H7 campaign", () => {
		const { aggregatePath, segmentPath } = writeH7Pair("pass", h7Segment());
		expect(() =>
			verifyH7Hosted(aggregatePath, segmentPath, H7_EXPECTATIONS),
		).not.toThrow();
	});

	test("rejects tampered segment and aggregate hashes", () => {
		const tamperedSegment = h7Segment();
		tamperedSegment.segmentHash = "0".repeat(64);
		const first = writeMalformedH7Pair("seg-hash", tamperedSegment);
		expect(() =>
			verifyH7Hosted(first.aggregatePath, first.segmentPath, H7_EXPECTATIONS),
		).toThrow(/hash/i);

		const second = writeH7Pair("agg-hash", h7Segment(), (aggregate) => {
			aggregate.aggregateHash = "0".repeat(64);
		});
		expect(() =>
			verifyH7Hosted(second.aggregatePath, second.segmentPath, H7_EXPECTATIONS),
		).toThrow(/hash/i);
	});

	test("rejects an aggregate that does not re-derive from its segment", () => {
		const { aggregatePath, segmentPath } = writeH7Pair(
			"rederive",
			h7Segment(),
			(aggregate) => {
				aggregate.totalDurationSeconds = 3600;
				aggregate.aggregateHash = sha256Hex({
					...aggregate,
					aggregateHash: undefined,
				});
			},
		);
		expect(() =>
			verifyH7Hosted(aggregatePath, segmentPath, H7_EXPECTATIONS),
		).toThrow(/re-derive|canonical/i);
	});

	test("rejects one wrong field at a time", () => {
		// Each case names the message that must reject it, so a refactor cannot
		// silently turn a specific binding into an incidental failure elsewhere.
		const cases: Array<[string, Record<string, unknown>, RegExp]> = [
			[
				"dirty tree",
				{ source: { head: H7_SHA, dirty: true } },
				/source tree cleanliness/i,
			],
			[
				"wrong head",
				{ source: { head: "e".repeat(40), dirty: false } },
				/source head commit/i,
			],
			[
				"missing workflow ref",
				{ workflowSource: { ref: null, sha: H7_SHA } },
				/workflowSource\.ref/i,
			],
			[
				"wrong workflow ref",
				{ workflowSource: { ref: "refs/heads/main", sha: H7_SHA } },
				/workflowSource\.ref/i,
			],
			[
				"missing workflow sha",
				{ workflowSource: { ref: H7_REF, sha: null } },
				/workflowSource\.sha/i,
			],
			[
				"wrong workflow sha",
				{ workflowSource: { ref: H7_REF, sha: "f".repeat(40) } },
				/workflowSource\.sha/i,
			],
			["wrong seed", { seed: "other-seed" }, /seed/i],
			[
				"wrong continuity token",
				{ continuityTokenDigest: "0".repeat(64) },
				/continuityTokenDigest/i,
			],
			["wrong runner type", { runnerType: "github-hosted" }, /runnerType/i],
			["wrong runner mode", { runnerMode: "shared" }, /runnerMode/i],
			["wrong runner profile", { runnerProfile: "large" }, /runnerProfile/i],
			[
				"wrong sessions rate",
				{ rates: { sessions: 501, datagramsPerSec: 500, streamsPerSec: 5 } },
				/rates\.sessions/i,
			],
			[
				"wrong datagram rate",
				{ rates: { sessions: 500, datagramsPerSec: 300, streamsPerSec: 5 } },
				/rates\.datagramsPerSec/i,
			],
			[
				"wrong stream rate",
				{ rates: { sessions: 500, datagramsPerSec: 500, streamsPerSec: 4 } },
				/rates\.streamsPerSec/i,
			],
			["wrong duration", { durationSeconds: 3600 }, /durationSeconds/i],
			// Both caught by the aggregator before the verifier's own check —
			// fail-closed either way, and the regex records which layer.
			["wrong segment count", { segmentCount: 2 }, /expected 2 segments/i],
			[
				"wrong segment index",
				{ segmentIndex: 2 },
				/missing or duplicate segment index/i,
			],
		];
		for (const [label, override, pattern] of cases) {
			const { aggregatePath, segmentPath } = (
				label === "wrong segment count" || label === "wrong segment index"
					? writeMalformedH7Pair
					: writeH7Pair
			)("neg", h7Segment(override));
			expect(
				() => verifyH7Hosted(aggregatePath, segmentPath, H7_EXPECTATIONS),
				label,
			).toThrow(pattern);
		}
	});

	test("rejects one wrong delivery field at a time", () => {
		const delivery = (
			patch: Record<string, unknown>,
		): Record<string, unknown> => ({
			mainLoad: {
				...h7Segment().mainLoad,
				datagramsSent: patch.datagramsSent ?? 1_000_000,
				datagramsReceived: patch.datagramsReceived ?? 990_000,
			},
			h7Delivery: {
				datagramBatchRequested: "64",
				datagramBatchResolved: 64,
				payloadDeliveryRequested: null,
				payloadDeliveryResolved: "arraybuffer",
				diagnosticsEnabled: false,
				diagnostics: null,
				datagramsSent: 1_000_000,
				datagramsReceived: 990_000,
				deliveryRatio: 0.99,
				...patch,
			},
		});
		const cases: Array<[string, Record<string, unknown>, RegExp]> = [
			[
				"requested batch",
				delivery({ datagramBatchRequested: "32" }),
				/datagramBatchRequested/i,
			],
			[
				"resolved batch",
				delivery({ datagramBatchResolved: 32 }),
				/datagramBatchResolved/i,
			],
			[
				"requested payload mode",
				delivery({ payloadDeliveryRequested: "buffer-copy" }),
				/payloadDeliveryRequested/i,
			],
			[
				"resolved payload mode",
				delivery({ payloadDeliveryResolved: "buffer-copy" }),
				/payloadDeliveryResolved/i,
			],
			[
				"diagnostics enabled",
				delivery({
					diagnosticsEnabled: true,
					diagnostics: { batchReadCalls: 1 },
				}),
				/diagnosticsEnabled/i,
			],
			[
				"low delivery ratio",
				delivery({ datagramsReceived: 900_000, deliveryRatio: 0.9 }),
				/delivery ratio/i,
			],
			[
				"no datagrams sent",
				delivery({ datagramsSent: 0, datagramsReceived: 0, deliveryRatio: 0 }),
				/no datagrams sent/i,
			],
			// Caught one layer earlier, by validateDeliveryRecord's finiteness
			// rule inside aggregateSegments.
			[
				"non-finite ratio",
				delivery({ deliveryRatio: null as unknown as number }),
				/non-finite or negative deliveryRatio/i,
			],
		];
		for (const [label, override, pattern] of cases) {
			const { aggregatePath, segmentPath } = (
				label === "non-finite ratio" || label === "no datagrams sent"
					? writeMalformedH7Pair
					: writeH7Pair
			)("delivery", h7Segment(override));
			expect(
				() => verifyH7Hosted(aggregatePath, segmentPath, H7_EXPECTATIONS),
				label,
			).toThrow(pattern);
		}
	});

	test("rejects a declared duration the wall span does not support", () => {
		// Exactly the hole the first draft shipped: a one-second span carrying a
		// single sample, self-declaring a two-hour run. Every other gate passed.
		const todaysHole = writeMalformedH7Pair(
			"hole",
			h7Segment({
				startedAtMs: 1_000,
				endedAtMs: 2_000,
				samples: h7Samples(1),
			}),
		);
		expect(() =>
			verifyH7Hosted(
				todaysHole.aggregatePath,
				todaysHole.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/wall span/i);

		// A five-minute run mislabeled as two hours.
		const short = writeMalformedH7Pair(
			"short",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + 300 * 1000,
				samples: h7Samples(10),
			}),
		);
		expect(() =>
			verifyH7Hosted(short.aggregatePath, short.segmentPath, H7_EXPECTATIONS),
		).toThrow(/wall span/i);

		// Span longer than declared is equally a mislabel.
		const long = writeH7Pair(
			"long",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + 14_400 * 1000,
			}),
		);
		expect(() =>
			verifyH7Hosted(long.aggregatePath, long.segmentPath, H7_EXPECTATIONS),
		).toThrow(/wall span/i);

		// Inside the stated tolerance the real overhead of a genuine run passes.
		const withinTolerance = writeH7Pair(
			"tolerated",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + (H7_DURATION_SECONDS + 120) * 1000,
			}),
		);
		expect(() =>
			verifyH7Hosted(
				withinTolerance.aggregatePath,
				withinTolerance.segmentPath,
				H7_EXPECTATIONS,
			),
		).not.toThrow();
	});

	test("boundary samples cannot substitute for missing periodic coverage", () => {
		const { aggregatePath, segmentPath } = writeH7Pair(
			"boundaries",
			h7Segment({
				samples: h7Samples(H7_SAMPLE_COUNT).map((row, i) =>
					i % 2 ? row : { ...row, observation: "boundary" as const },
				),
			}),
		);
		expect(() =>
			verifyH7Hosted(aggregatePath, segmentPath, H7_EXPECTATIONS),
		).toThrow(/memory samples, below/);
	});
	test("H7 identifies a pre-start first sample before general chronology replay", () => {
		const samples = h7Samples(H7_SAMPLE_COUNT).map((row, i) =>
			i === 0 ? { ...row, ts_ms: H7_STARTED_AT_MS - 1 } : row,
		);
		const early = h7Segment({ samples });
		const pair = writeMalformedH7Pair("early-first", early);
		expect(
			() =>
				verifyH7Hosted(pair.aggregatePath, pair.segmentPath, H7_EXPECTATIONS),
			"H7 pre-start diagnostic",
		).toThrow(
			`sample timestamped ${H7_STARTED_AT_MS - 1} outside the segment wall span`,
		);
		expect(
			() => aggregateSegments([early]),
			"aggregation independently rejects early first sample",
		).toThrow("invalid sample chronology");
	});

	test("rejects duplicate and reversed interior timestamps with intact endpoints", () => {
		for (const offset of [0, -1]) {
			const samples = h7Samples(H7_SAMPLE_COUNT);
			samples[12]!.ts_ms = samples[11]!.ts_ms + offset;
			const pair = writeMalformedH7Pair(
				"order" + offset,
				h7Segment({ samples }),
			);
			expect(() =>
				verifyH7Hosted(pair.aggregatePath, pair.segmentPath, H7_EXPECTATIONS),
			).toThrow("strictly increasing");
		}
	});
	test("rejects a sample series that does not actually cover the wall span", () => {
		// All three of these carry a full 240-sample count and were accepted by
		// the count-only floor. A count is not a density.
		const oneInstant = writeMalformedH7Pair(
			"instant",
			h7Segment({
				samples: h7Samples(H7_SAMPLE_COUNT).map((sample) => ({
					...sample,
					ts_ms: H7_STARTED_AT_MS + 1000,
				})),
			}),
		);
		expect(() =>
			verifyH7Hosted(
				oneInstant.aggregatePath,
				oneInstant.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/share one timestamp/i);

		// 240 samples crammed into 240s of a declared 7200s span.
		const crammed = writeMalformedH7Pair(
			"crammed",
			h7Segment({
				samples: h7Samples(H7_SAMPLE_COUNT).map((sample, index) => ({
					...sample,
					ts_ms: H7_STARTED_AT_MS + index * 1000,
				})),
			}),
		);
		expect(() =>
			verifyH7Hosted(
				crammed.aggregatePath,
				crammed.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/sample series spans/i);

		// Timestamps entirely outside [startedAtMs, endedAtMs].
		const outside = writeMalformedH7Pair(
			"outside",
			h7Segment({
				samples: h7Samples(H7_SAMPLE_COUNT).map((sample) => ({
					...sample,
					ts_ms: sample.ts_ms + H7_DURATION_SECONDS * 1000 * 2,
				})),
			}),
		);
		expect(() =>
			verifyH7Hosted(
				outside.aggregatePath,
				outside.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/outside the segment wall span/i);
	});

	test("bounds the wall span asymmetrically: never short, boundedly long", () => {
		// A genuine run's span is always >= the declared duration, because the
		// harness awaits its poller (which itself runs to DURATION + 90s) before
		// reading endedAtMs. Anything shorter cannot legitimately occur.
		const shortBySecond = writeMalformedH7Pair(
			"short1s",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + (H7_DURATION_SECONDS - 1) * 1000,
			}),
		);
		expect(() =>
			verifyH7Hosted(
				shortBySecond.aggregatePath,
				shortBySecond.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/shorter than the declared/i);

		// The old symmetric -600s arm admitted a 110-minute run labelled two
		// hours; it must not any more.
		const oneHundredTen = writeMalformedH7Pair(
			"110min",
			h7Segment({ endedAtMs: H7_STARTED_AT_MS + 6600 * 1000 }),
		);
		expect(() =>
			verifyH7Hosted(
				oneHundredTen.aggregatePath,
				oneHundredTen.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/shorter than the declared/i);

		// Upper boundary: +300s passes, +301s does not.
		const atUpperBound = writeH7Pair(
			"upper-ok",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + (H7_DURATION_SECONDS + 300) * 1000,
			}),
		);
		expect(() =>
			verifyH7Hosted(
				atUpperBound.aggregatePath,
				atUpperBound.segmentPath,
				H7_EXPECTATIONS,
			),
		).not.toThrow();

		const overUpperBound = writeH7Pair(
			"upper-bad",
			h7Segment({
				endedAtMs: H7_STARTED_AT_MS + (H7_DURATION_SECONDS + 301) * 1000,
			}),
		);
		expect(() =>
			verifyH7Hosted(
				overUpperBound.aggregatePath,
				overUpperBound.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/exceeds the declared/i);
	});

	test("requires a throughput floor the H7 claim actually depends on", () => {
		// 1,000,000 for the 2h lane, expressed per hour so it scales.
		const atFloor = writeH7Pair("tp-ok", h7Segment());
		expect(() =>
			verifyH7Hosted(
				atFloor.aggregatePath,
				atFloor.segmentPath,
				H7_EXPECTATIONS,
			),
		).not.toThrow();

		for (const sent of [100_000, 999_999]) {
			const belowFloor = writeH7Pair(
				"tp-low",
				h7Segment({
					mainLoad: {
						...h7Segment().mainLoad,
						datagramsSent: sent,
						datagramsReceived: sent - 500,
					},
					h7Delivery: {
						datagramBatchRequested: "64",
						datagramBatchResolved: 64,
						payloadDeliveryRequested: null,
						payloadDeliveryResolved: "arraybuffer",
						diagnosticsEnabled: false,
						diagnostics: null,
						datagramsSent: sent,
						datagramsReceived: sent - 500,
						deliveryRatio: (sent - 500) / sent,
					},
				}),
			);
			expect(
				() =>
					verifyH7Hosted(
						belowFloor.aggregatePath,
						belowFloor.segmentPath,
						H7_EXPECTATIONS,
					),
				`sent=${sent}`,
			).toThrow(/throughput floor/i);
		}
	});

	test("rejects a segment whose sampler died partway through", () => {
		const fullSpanMs = H7_DURATION_SECONDS * 1000;

		// A sampler that stops early fails BOTH gates: too few rows, and a
		// series covering too little of the run. At the real 30s cadence 192
		// rows reach only 5730s of the 7200s span, so the span gate speaks
		// first — which is the more precise diagnosis of what went wrong.
		const truncated = writeMalformedH7Pair(
			"truncated",
			h7Segment({ samples: h7Samples(192) }),
		);
		expect(() =>
			verifyH7Hosted(
				truncated.aggregatePath,
				truncated.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/sample series spans/i);

		// The count floor in isolation: rows thinned but still covering the run.
		// 7200s at one sample per 30s is 240 expected, so 192 is the boundary.
		for (const count of [1, 100, 191]) {
			const sparse = writeMalformedH7Pair(
				"sparse",
				h7Segment({ samples: h7Samples(count, 1200, fullSpanMs) }),
			);
			expect(
				() =>
					verifyH7Hosted(
						sparse.aggregatePath,
						sparse.segmentPath,
						H7_EXPECTATIONS,
					),
				`count=${count}`,
			).toThrow(/memory samples, below/i);
		}
		const atFloor = writeH7Pair(
			"floor",
			h7Segment({ samples: h7Samples(192, 1200, fullSpanMs) }),
		);
		expect(() =>
			verifyH7Hosted(
				atFloor.aggregatePath,
				atFloor.segmentPath,
				H7_EXPECTATIONS,
			),
		).not.toThrow();
	});

	test("rejects a missing or unobserved datagram-echo operation class", () => {
		const notRequired = writeMalformedH7Pair(
			"noreq",
			h7Segment({
				requiredOperationClasses: [
					"uni-echo",
					"bidi-echo",
					"stream-reset",
					"stop-sending",
					"idle-peers",
					"overload",
					"reconnect-churn",
					"cert-rotation",
				],
			}),
		);
		expect(() =>
			verifyH7Hosted(
				notRequired.aggregatePath,
				notRequired.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/did not require the datagram-echo/i);

		const unobserved = writeMalformedH7Pair(
			"noobs",
			h7Segment({
				observedOperationCounts: {
					"datagram-echo": 0,
					"uni-echo": 3,
					"bidi-echo": 3,
					"stream-reset": 2,
					"stop-sending": 2,
					"idle-peers": 1,
					overload: 1,
					"reconnect-churn": 1,
					"cert-rotation": 1,
				},
			}),
		);
		// Caught one layer earlier, by the aggregator's required-class rule.
		expect(() =>
			verifyH7Hosted(
				unobserved.aggregatePath,
				unobserved.segmentPath,
				H7_EXPECTATIONS,
			),
		).toThrow(/missing required operation class datagram-echo/i);
	});

	test("rejects an excessive charged peak, heap debug, and a wrong breaker", () => {
		// A full series, so this fails on the ceiling rather than on density.
		const overCeiling = h7Samples(H7_SAMPLE_COUNT);
		const spike = overCeiling[10];
		if (spike) spike.rss = H7_RSS_CEIL_MB + 1;
		const peak = writeMalformedH7Pair(
			"peak",
			h7Segment({ samples: overCeiling }),
		);
		expect(() =>
			verifyH7Hosted(peak.aggregatePath, peak.segmentPath, H7_EXPECTATIONS),
		).toThrow(/peak|ceiling/i);

		for (const knobs of [
			{ heapDebug: true, heapDebugIntervalMs: 60_000, committedAbortMb: 2200 },
			{ heapDebug: false, heapDebugIntervalMs: 60_000, committedAbortMb: 1500 },
		]) {
			const run = writeH7Pair("knobs", h7Segment({ debugKnobs: knobs }));
			expect(() =>
				verifyH7Hosted(run.aggregatePath, run.segmentPath, H7_EXPECTATIONS),
			).toThrow(knobs.heapDebug ? /heapDebug/ : /committedAbortMb/);
		}
	});

	test("rejects a wrong expected SHA and non-baseline final gauges", () => {
		const clean = writeH7Pair("sha", h7Segment());
		expect(() =>
			verifyH7Hosted(clean.aggregatePath, clean.segmentPath, {
				...H7_EXPECTATIONS,
				sha: "9".repeat(40),
			}),
		).toThrow(/sha|commit/i);
		expect(() =>
			verifyH7Hosted(clean.aggregatePath, clean.segmentPath, {
				...H7_EXPECTATIONS,
				continuityToken: "not-the-token",
			}),
		).toThrow(/continuity/i);

		const drifted = h7Segment();
		const finalMetrics = drifted.finalMetrics as Record<string, number>;
		finalMetrics.sessionsActive = 3;
		const sealed = seal(drifted);
		const run = writeMalformedH7Pair("gauges", sealed);
		expect(() =>
			verifyH7Hosted(run.aggregatePath, run.segmentPath, H7_EXPECTATIONS),
		).toThrow(/cleanup did not recover to baseline/);
	});

	test("records the resolved knob and ceiling and carries them into the aggregate", () => {
		// The knobs are resolved at import. Use a fresh process with a
		// request above both caps, distinct from either resolved value.
		const probe = spawnSync(
			process.execPath,
			[
				"-e",
				`import { resolveH7Delivery, RSS_CEIL_MB } from ${JSON.stringify(HARNESS)};
				console.log(JSON.stringify({ ceiling: RSS_CEIL_MB,
					delivery: resolveH7Delivery({datagramsSent: 4, datagramsReceived: 3}) }));`,
			],
			{
				env: {
					...process.env,
					SOAK_SESSIONS: "250",
					SOAK_RSS_CEIL_MB: "1750",
					WEBTRANSPORT_DATAGRAM_BATCH: "999",
					WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS: "0",
					WEBTRANSPORT_PAYLOAD_DELIVERY: "buffer-copy",
				},
				encoding: "utf8",
				timeout: 10000,
				killSignal: "SIGKILL",
			},
		);
		expect(probe.status, probe.stderr).toBe(0);
		expect(JSON.parse(probe.stdout)).toEqual({
			ceiling: 1024,
			delivery: {
				datagramBatchRequested: "999",
				datagramBatchResolved: 256,
				payloadDeliveryRequested: "buffer-copy",
				payloadDeliveryResolved: "buffer-copy",
				diagnosticsEnabled: false,
				diagnostics: null,
				datagramsSent: 4,
				datagramsReceived: 3,
				deliveryRatio: 0.75,
			},
		});

		const aggregate = aggregateSegments([h7Segment()]) as unknown as Record<
			string,
			unknown
		>;
		expect(aggregate.runnerType).toBe("self-hosted");
		expect(aggregate.runnerMode).toBe("dedicated");
		expect(aggregate.runnerProfile).toBe("h7-fixed-large");
		expect(aggregate.rates).toEqual({
			sessions: 500,
			datagramsPerSec: 500,
			streamsPerSec: 5,
		});
		expect(aggregate.workflowSource).toEqual({ ref: H7_REF, sha: H7_SHA });
		expect(aggregate.source).toEqual({ head: H7_SHA, dirty: false });
		expect((aggregate.thresholds as { rssCeilMb: number }).rssCeilMb).toBe(
			H7_RSS_CEIL_MB,
		);
		expect(
			(aggregate.h7Delivery as { datagramBatchResolved: number })
				.datagramBatchResolved,
		).toBe(64);
		expect(aggregate.datagramsSent).toBe(1_000_000);
		expect(aggregate.datagramsReceived).toBe(990_000);
		expect(aggregate.deliveryRatio).toBeCloseTo(0.99, 6);
		// The counters themselves are per-segment measurement, not configuration.
		expect(aggregate.h7Delivery).not.toHaveProperty("diagnostics");
	});

	test("verify-h7-hosted exits nonzero from the CLI on a mismatch", () => {
		const { aggregatePath, segmentPath } = writeH7Pair("cli", h7Segment());
		const args = (sha: string, ref = H7_REF) => [
			HARNESS,
			"verify-h7-hosted",
			aggregatePath,
			segmentPath,
			"--sha",
			sha,
			"--batch",
			"64",
			"--rss-ceil-mb",
			String(H7_RSS_CEIL_MB),
			"--duration-seconds",
			String(H7_DURATION_SECONDS),
			"--seed",
			H7_SEED,
			"--continuity-token",
			H7_TOKEN,
			"--workflow-ref",
			ref,
		];
		const ok = runBounded(process.execPath, args(H7_SHA));
		expect(ok.status, "hosted successful exit").toBe(0);
		expect(ok.stdout.trim(), "hosted success banner").toBe(
			"soak-addon: H7 hosted PASS",
		);

		const other = "9".repeat(40);
		const wrongRef = runBounded(process.execPath, args(other));
		expect(wrongRef.status, "workflow mismatch exit").toBe(1);
		expect(wrongRef.stderr, "workflow mismatch cause").toContain(
			`expected workflow ref must name the expected commit: expected "refs/tags/h7-batch-delivery-${other}", found "${H7_REF}"`,
		);
		expect(wrongRef.stdout, "no success on wrong tag").not.toContain(
			"soak-addon: H7 hosted PASS",
		);

		const bad = runBounded(
			process.execPath,
			args(other, `refs/tags/h7-batch-delivery-${other}`),
		);
		expect(bad.status, "artifact mismatch exit").toBe(1);
		expect(bad.stderr, "artifact mismatch cause").toContain(
			`segment candidateCommit: expected "${other}", found "${H7_SHA}"`,
		);
		expect(bad.stdout, "no success on wrong candidate").not.toContain(
			"soak-addon: H7 hosted PASS",
		);
	});
});

describe("soak trend analysis", () => {
	test("rejects sustained RSS growth after a stress phase", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 24,
				fd: 10,
				sockets: 4,
				sessions: 10,
				streams: 10,
				sessionTasks: 1,
				streamTasks: 1,
				queued: 0,
			},
			{
				ts_ms: 60_000,
				phase: "baseline",
				rss: 102,
				heapUsedMb: 25,
				fd: 10,
				sockets: 4,
				sessions: 10,
				streams: 10,
				sessionTasks: 1,
				streamTasks: 1,
				queued: 0,
			},
			{
				ts_ms: 120_000,
				phase: "overload",
				rss: 180,
				heapUsedMb: 42,
				fd: 12,
				sockets: 7,
				sessions: 20,
				streams: 30,
				sessionTasks: 3,
				streamTasks: 4,
				queued: 2_000_000,
			},
			{
				ts_ms: 180_000,
				phase: "overload",
				rss: 190,
				heapUsedMb: 44,
				fd: 13,
				sockets: 8,
				sessions: 20,
				streams: 30,
				sessionTasks: 3,
				streamTasks: 4,
				queued: 2_100_000,
			},
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 300,
				heapUsedMb: 39,
				fd: 13,
				sockets: 8,
				sessions: 10,
				streams: 10,
				sessionTasks: 2,
				streamTasks: 2,
				queued: 0,
			},
			{
				ts_ms: 300_000,
				phase: "recovery",
				rss: 340,
				heapUsedMb: 38,
				fd: 13,
				sockets: 8,
				sessions: 10,
				streams: 10,
				sessionTasks: 2,
				streamTasks: 2,
				queued: 0,
			},
		];
		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "overload",
					startedAtMs: 120_000,
					endedAtMs: 180_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);
		expect(result.pass).toBe(false);
		expect(
			result.failures.some((failure) => failure.includes("charged memory")),
		).toBe(true);
	});

	test("separates socket recovery from sustained heap drift", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sockets: 2,
				sessions: 10,
				streams: 10,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			} as Sample,
			{
				ts_ms: 60_000,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 10,
				streams: 10,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			} as Sample,
			{
				ts_ms: 120_000,
				phase: "overload",
				rss: 130,
				heapUsedMb: 45,
				fd: 12,
				sockets: 6,
				sessions: 20,
				streams: 20,
				sessionTasks: 3,
				streamTasks: 3,
				queued: 1_000_000,
			} as Sample,
			{
				ts_ms: 180_000,
				phase: "recovery",
				rss: 105,
				heapUsedMb: 41,
				fd: 11,
				sockets: 5,
				sessions: 10,
				streams: 10,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			} as Sample,
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 104,
				heapUsedMb: 40,
				fd: 11,
				sockets: 5,
				sessions: 10,
				streams: 10,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			} as Sample,
		];

		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "overload",
					startedAtMs: 120_000,
					endedAtMs: 180_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);

		expect(result.pass).toBe(false);
		expect(result.failures).toContainEqual(
			expect.stringContaining("phase overload recovery sockets"),
		);
		expect(result.failures.join("\n")).not.toContain("heap drift");
		const heapOnly = samples.map((sample) => ({
			...sample,
			sockets: 2,
			heapUsedMb: sample.phase === "recovery" ? 220 : 20,
		}));
		const drift = evaluateTrendAndRecovery(
			heapOnly,
			[
				{
					name: "overload",
					startedAtMs: 120000,
					endedAtMs: 180000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);
		expect(drift.pass).toBe(false);
		expect(drift.failures).toContainEqual(
			expect.stringContaining("heap drift"),
		);
	});

	test("does not flag recovered overload peaks as RSS or heap drift", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 60_000,
				phase: "steady-state",
				rss: 102,
				heapUsedMb: 22,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 120_000,
				phase: "steady-state",
				rss: 103,
				heapUsedMb: 23,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 180_000,
				phase: "overload",
				rss: 185,
				heapUsedMb: 48,
				fd: 14,
				sockets: 6,
				sessions: 20,
				streams: 32,
				sessionTasks: 3,
				streamTasks: 4,
				queued: 1_500_000,
			},
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 104,
				heapUsedMb: 24,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 300_000,
				phase: "recovery",
				rss: 103,
				heapUsedMb: 23,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
		];

		// A distinct recovery observation between steady load and overload.
		samples.splice(3, 0, {
			...(samples[2] as Sample),
			ts_ms: 150_000,
			phase: "recovery",
			observation: "recovery",
		});
		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "steady-state",
					startedAtMs: 60_000,
					endedAtMs: 120_000,
					pass: true,
					notes: [],
				},
				{
					name: "overload",
					startedAtMs: 180_000,
					endedAtMs: 180_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);

		expect(
			result.failures,
			"recovered phases have no drift or resource failures",
		).toEqual([]);
		expect(result.pass).toBe(true);
		// The middle third contains 103/23 and the overload peak 185/48.
		// The final three periodic samples contain two recovery readings.
		expect(
			result.phaseMedians["warm-reference"],
			"middle third medians",
		).toMatchObject({
			count: 2,
			rssMb: 144,
			heapUsedMb: 35.5,
		});
		expect(
			result.phaseMedians.tail,
			"tail medians after recovery",
		).toMatchObject({
			count: 3,
			rssMb: 104,
			heapUsedMb: 24,
		});
	});

	// Supply a separate healthy recovery window after every phase. With a
	// steady baseline of 10 descriptors, 12 sessions and 2 sockets, the
	// inclusive recovery bounds are 14, 15 and 4 (TEST_CONTRACTS.md).
	const recoveryPhases = [
		"steady-state",
		"overload",
		"idle-peers",
		"reconnect-churn",
		"cert-rotation",
	].map((name, i) => ({
		name,
		startedAtMs: 1000 + i * 3000,
		endedAtMs: 2000 + i * 3000,
		pass: true,
		notes: [],
	}));
	for (const target of recoveryPhases) {
		test(`independent soak recovery for ${target.name}`, () => {
			const baseline = {
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sessions: 12,
				sockets: 2,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			};
			const check = (
				patch: Partial<Pick<Sample, "fd" | "sessions" | "sockets">>,
			) => {
				const samples: Sample[] = recoveryPhases.flatMap((phase) => [
					{ ...baseline, phase: phase.name, ts_ms: phase.startedAtMs },
					{ ...baseline, phase: phase.name, ts_ms: phase.endedAtMs },
					{
						...baseline,
						phase: "recovery",
						observation: "recovery" as const,
						ts_ms: phase.endedAtMs + 500,
						...(phase === target ? { streams: 64, ...patch } : {}),
					},
				]);
				return evaluateTrendAndRecovery(
					samples,
					recoveryPhases,
					512 * 1024 * 1024,
				);
			};
			expect(check({}), "stream churn alone").toMatchObject({
				pass: true,
				failures: [],
			});
			expect(
				check({ fd: 14, sessions: 15, sockets: 4 }),
				"inclusive recovery bounds",
			).toMatchObject({ pass: true, failures: [] });
			for (const [gauge, value] of [
				["fd", 15],
				["sessions", 16],
				["sockets", 5],
			] as const) {
				const result = check({ [gauge]: value });
				expect(result.pass, `independent ${gauge} recovery verdict`).toBe(
					false,
				);
				expect(result.failures, `only ${gauge} must fail`).toEqual([
					expect.stringContaining(
						`phase ${target.name} recovery ${gauge} ${value} `,
					),
				]);
			}
		});
	}

	test("rejects steady-state recovery with elevated fd and sessions despite transient stream churn", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 60_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 120_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 180_000,
				phase: "recovery",
				rss: 101,
				heapUsedMb: 21,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 64,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 101,
				heapUsedMb: 21,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 64,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
		];

		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "steady-state",
					startedAtMs: 60_000,
					endedAtMs: 120_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);

		expect(result.pass).toBe(false);
		expect(
			result.failures.some((failure) => failure.includes("recovery fd")),
		).toBe(true);
		expect(
			result.failures.some((failure) => failure.includes("recovery sessions")),
		).toBe(true);
		// Per-phase stream recovery was removed deliberately (churn variance
		// under the continuous main load); stuck streams are asserted by the
		// run-final streamsActive===0 requirement instead.
		expect(
			result.failures.some((failure) => failure.includes("recovery streams")),
		).toBe(false);
	});

	test("rejects overload recovery with elevated fd and sessions despite transient stream churn", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 60_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 120_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 180_000,
				phase: "overload",
				rss: 140,
				heapUsedMb: 32,
				fd: 14,
				sockets: 5,
				sessions: 20,
				streams: 30,
				sessionTasks: 2,
				streamTasks: 2,
				queued: 800_000,
			},
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 104,
				heapUsedMb: 22,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 24,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 300_000,
				phase: "recovery",
				rss: 104,
				heapUsedMb: 22,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 24,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
		];

		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "steady-state",
					startedAtMs: 60_000,
					endedAtMs: 120_000,
					pass: true,
					notes: [],
				},
				{
					name: "overload",
					startedAtMs: 180_000,
					endedAtMs: 180_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);

		expect(result.pass).toBe(false);
		expect(result.failures).toContainEqual(
			expect.stringContaining("phase overload recovery fd"),
		);
		expect(result.failures).toContainEqual(
			expect.stringContaining("phase overload recovery sessions"),
		);
		expect(result.failures.join("\n")).not.toContain("recovery streams");
	});

	test("rejects reconnect-churn recovery with elevated fd and sessions despite transient stream churn", () => {
		const samples: Sample[] = [
			{
				ts_ms: 0,
				phase: "baseline",
				rss: 100,
				heapUsedMb: 20,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 60_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 120_000,
				phase: "steady-state",
				rss: 101,
				heapUsedMb: 21,
				fd: 10,
				sockets: 2,
				sessions: 12,
				streams: 18,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 180_000,
				phase: "reconnect-churn",
				rss: 125,
				heapUsedMb: 28,
				fd: 13,
				sockets: 4,
				sessions: 18,
				streams: 26,
				sessionTasks: 2,
				streamTasks: 2,
				queued: 200_000,
			},
			{
				ts_ms: 240_000,
				phase: "recovery",
				rss: 103,
				heapUsedMb: 22,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 24,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
			{
				ts_ms: 300_000,
				phase: "recovery",
				rss: 103,
				heapUsedMb: 22,
				fd: 15,
				sockets: 2,
				sessions: 16,
				streams: 24,
				sessionTasks: 0,
				streamTasks: 0,
				queued: 0,
			},
		];

		const result = evaluateTrendAndRecovery(
			samples,
			[
				{
					name: "steady-state",
					startedAtMs: 60_000,
					endedAtMs: 120_000,
					pass: true,
					notes: [],
				},
				{
					name: "reconnect-churn",
					startedAtMs: 180_000,
					endedAtMs: 180_000,
					pass: true,
					notes: [],
				},
			],
			512 * 1024 * 1024,
		);

		expect(result.pass).toBe(false);
		expect(result.failures).toContainEqual(
			expect.stringContaining("phase reconnect-churn recovery fd"),
		);
		expect(result.failures).toContainEqual(
			expect.stringContaining("phase reconnect-churn recovery sessions"),
		);
		expect(result.failures.join("\n")).not.toContain("recovery streams");
	});
});

describe("binds delivery evidence to main load", () => {
	test("recomputes the delivery fraction from matching integer counts", () => {
		const valid = h7Segment();
		valid.h7Delivery.datagramsReceived = 950_000;
		valid.mainLoad.datagramsReceived = 950_000;
		recordChild(valid.mainLoad);
		valid.h7Delivery.deliveryRatio = 0.95;
		const pair = writeH7Pair("ratio-edge", seal(valid));
		expect(() =>
			verifyH7Hosted(pair.aggregatePath, pair.segmentPath, H7_EXPECTATIONS),
		).not.toThrow();
		valid.h7Delivery.deliveryRatio = 0.99;
		expect(() => aggregateSegments([seal(valid)])).toThrow(
			"deliveryRatio disagrees with datagram counters",
		);
	});

	for (const field of ["datagramsSent", "datagramsReceived"] as const) {
		test(`rejects a resealed segment with contradictory ${field}`, () => {
			const seg = h7Segment();
			seg.mainLoad[field] += 1;
			expect(() => aggregateSegments([seal(seg)])).toThrow(
				`${field} disagrees with mainLoad`,
			);
		});
		test(`requires safe integer ${field} even when both records agree`, () => {
			for (const invalid of [999_999.5, Number.MAX_SAFE_INTEGER + 1]) {
				const seg = h7Segment();
				seg.h7Delivery[field] = invalid;
				seg.mainLoad[field] = invalid;
				seg.h7Delivery.deliveryRatio =
					seg.h7Delivery.datagramsReceived / seg.h7Delivery.datagramsSent;
				expect(() => aggregateSegments([seal(seg)]), String(invalid)).toThrow(
					`invalid ${field}`,
				);
			}
		});
	}

	test("rejects more echoes than sends even with a matching ratio", () => {
		const seg = h7Segment();
		seg.h7Delivery.datagramsReceived = 1_000_001;
		seg.mainLoad.datagramsReceived = 1_000_001;
		seg.h7Delivery.deliveryRatio = 1_000_001 / 1_000_000;
		expect(() => aggregateSegments([seal(seg)])).toThrow(
			"datagramsReceived exceeds datagramsSent",
		);
	});

	test("rejects unsafe aggregate totals of individually valid counts", () => {
		const first = segment(1);
		first.mainLoad.datagramsSent = Number.MAX_SAFE_INTEGER;
		first.h7Delivery.datagramsSent = Number.MAX_SAFE_INTEGER;
		first.h7Delivery.deliveryRatio = 800 / Number.MAX_SAFE_INTEGER;
		recordChild(first.mainLoad);
		seal(first);
		expect(() =>
			aggregateSegments([
				first,
				segment(2, { previousFinalHash: first.finalStateHash }),
			]),
		).toThrow("unsafe aggregate datagram totals");
	});
});

test("offline isolated verifier redundancy probe", () => {
	const dir = mkdtempSync(join(tmpdir(), "soak-verifier-"));
	tempRoots.push(dir);
	const path = join(dir, "segment.json");
	const verify = (seg: SegmentArtifact) => {
		writeFileSync(path, JSON.stringify(seal(seg)));
		return runBounded("bun", [
			"tools/load/soak-addon.ts",
			"verify-segment",
			path,
		]);
	};
	const clean = verify(segment(1));
	expect(clean.status, clean.stderr).toBe(0);
	const missing = segment(1);
	missing.requiredOperationClasses = missing.requiredOperationClasses.filter(
		(x) => x !== "stop-sending",
	);
	const a = verify(missing);
	expect(a.status).toBe(1);
	expect(a.stderr).toContain(
		"did not require the stop-sending operation class",
	);
	const zero = segment(1);
	zero.observedOperationCounts["stop-sending"] = 0;
	const b = verify(zero);
	expect(b.status).toBe(1);
	expect(b.stderr).toContain("missing required operation class stop-sending");
	const socket = segment(1);
	socket.baselineMetrics.sockets = -1;
	const c = verify(socket);
	expect(c.status).toBe(1);
	expect(c.stderr).toContain("invalid baselineMetrics.sockets");
});
