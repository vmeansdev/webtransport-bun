#!/usr/bin/env bun

/**
 * Long-run soak harness for the addon server.
 *
 * Modes:
 * - default / `run`: execute one segment and write a tamper-evident artifact
 * - `aggregate <files-or-dirs...>`: verify a full multi-segment campaign chain
 *
 * The workflow never starts 24h/72h campaigns automatically. It only provides
 * the exact bounded segment harness and aggregation gates needed to validate a
 * final immutable candidate.
 */

import { execFileSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import {
	appendFileSync,
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	readlinkSync,
	realpathSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { basename, extname, join, resolve } from "node:path";
import { $ } from "bun";

import {
	__TESTING__,
	createServer,
	DEFAULT_LIMITS,
	releaseNativeMemory,
	type WebTransportServer,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../packages/webtransport/src/index.ts";
import {
	type GeneratedCert,
	generateLocalhostCert,
} from "../../packages/webtransport/test/helpers/certs.ts";
import { readPhysFootprintMb } from "./distributed-scale.ts";

import { type Observation, observeCampaign } from "./soak-sampler.ts";

const ROOT = process.cwd();
const CLIENT_BIN = `${ROOT}/target/release/load-client`;
const DURATION = parseInt(process.env.SOAK_DURATION ?? "1800", 10);
const SESSIONS = parseInt(process.env.SOAK_SESSIONS ?? "500", 10);
const DATAGRAMS_PER_SEC = parseInt(
	process.env.SOAK_DATAGRAMS_PER_SEC ?? "500",
	10,
);
const STREAMS_PER_SEC = parseInt(process.env.SOAK_STREAMS_PER_SEC ?? "5", 10);
const MAX_SESSION_ERRORS = Math.ceil(SESSIONS * 0.5);
const MAX_DATAGRAM_ERRORS = 5000;
const MAX_STREAM_ERRORS = 2000;
// 0.3: on a slow shared runner a 2-minute campaign's warm-up tail continues
// into the tail window (observed +20.2% charged drift with every phase and
// structural rule green — the middle-third warm reference is still warming
// at that scale). A genuine leak in the long campaigns this same rule
// guards (1h/24h/72h) accumulates far past 30%; the absolute arm still
// applies too.
const RSS_TREND_MAX_REL = parseFloat(
	process.env.SOAK_RSS_TREND_MAX_REL ?? "0.3",
);
const RSS_TREND_MIN_ABS_MB = parseFloat(
	process.env.SOAK_RSS_TREND_MIN_ABS_MB ?? "32",
);
// Peak ceiling scales with the configured session count: the overload phase
// deliberately runs 0.6*SESSIONS extra sessions with a doubled datagram
// flood, and its legitimate charged peak is proportional to that load (the
// fixed 1GB default predated the overload phase at SESSIONS=500). The floor
// keeps small-profile runs (droplet tiny = 50 sessions) strict.
// 3.5MB/session: observed overload-burst peaks at SESSIONS=500 range
// 1073-1322MB across identical runs (scheduling variance), so 1750MB gives
// ~30% headroom over the worst observed while still failing a 2x runaway.
export function loadProportionalRssCeilMb(sessions: number): number {
	return Math.max(1024, sessions * 3.5);
}

/**
 * Resolve the charged-memory ceiling.
 *
 * A dispatched `SOAK_RSS_CEIL_MB` may only *tighten* the load-proportional
 * default, never loosen it. The hosted H7 lane needs 1750 because 1024 sits
 * below its legitimately observed 1073-1322MB overload peaks at 500 sessions —
 * a false-red fix scoped to that one lane. But the workflow propagates the
 * input to every segment step, and handing a 250-session 1h run the same 1750
 * would loosen a gate the H7 work never intended to touch. At 500 sessions the
 * two numbers are identical (500 x 3.5 = 1750), so clamping costs H7 nothing.
 *
 * Fails closed on a malformed or non-positive value: the previous parseFloat
 * turned a typo into NaN, and every `peak > NaN` comparison is false, which
 * silently disabled the ceiling instead of aborting.
 */
export function resolveRssCeilMb(
	requested: string | undefined,
	sessions: number,
): number {
	const proportional = loadProportionalRssCeilMb(sessions);
	if (requested === undefined || requested === "") return proportional;
	const value = Number(requested);
	if (!Number.isFinite(value) || value <= 0) {
		throw new Error(
			`SOAK_RSS_CEIL_MB=${JSON.stringify(requested)} is not a positive number`,
		);
	}
	return Math.min(value, proportional);
}

export const RSS_CEIL_MB = resolveRssCeilMb(
	process.env.SOAK_RSS_CEIL_MB,
	SESSIONS,
);
const GAP_LIMIT_MS = 300_000;
function continuityLimit(key: string, maximum: number): number {
	const raw = process.env[key];
	if (raw === undefined) return maximum;
	if (!/^\d+$/.test(raw) || Number(raw) > maximum)
		throw new Error("invalid continuity limit: " + key);
	return Number(raw);
}
const MAX_AGGREGATE_GAP_MS = continuityLimit(
	"SOAK_MAX_SEGMENT_GAP_MS",
	GAP_LIMIT_MS,
);
const OVERLAP_SKEW_MS = continuityLimit(
	"SOAK_MAX_SEGMENT_OVERLAP_SKEW_MS",
	5000,
);
const SEGMENT_MAX_SECONDS = 6 * 60 * 60;
const DEFAULT_SAMPLE_INTERVAL_MS = 30_000;
// Bun <=1.3.13 leaks one WritableStream + rejection Error per server bidi
// stream whose writer.close() rejects (the STOP_SENDING teardown path every
// load-bidi stream takes) — enough to OOM a long soak. Segment evidence must
// never be generated on such a runtime, and aggregation must reject segments
// that were.
const MIN_BUN_VERSION = "1.5.0";

/** Strict semver floor: every part must be a bare integer. Prereleases and
 * malformed strings fail closed (a "1.3.14-canary" predates the fix). */
export function bunVersionAtLeast(actual: string, floor: string): boolean {
	const parse = (v: string): [number, number, number] | null => {
		if (typeof v !== "string") return null;
		const parts = v.split(".");
		if (parts.length !== 3) return null;
		if (!parts.every((part) => /^(0|[1-9]\d*)$/.test(part))) return null;
		const nums = parts.map(Number);
		if (!nums.every(Number.isSafeInteger)) return null;
		return [nums[0] ?? 0, nums[1] ?? 0, nums[2] ?? 0];
	};
	const a = parse(actual);
	const f = parse(floor);
	if (!a || !f) return false;
	const cmp = a[0] - f[0] || a[1] - f[1] || a[2] - f[2];
	return cmp >= 0;
}

/** Called from runSegment(), not at module load: aggregation and the pure
 * analysis helpers only read artifacts produced elsewhere and stay importable
 * on any runtime. */
function assertBunVersion(): void {
	if (
		!bunVersionAtLeast(Bun.version, MIN_BUN_VERSION) ||
		bunVersionAtLeast(Bun.version, "1.6.0")
	) {
		throw new Error(
			`soak-addon requires Bun >= ${MIN_BUN_VERSION} and < 1.6.0 (found ${Bun.version}): ` +
				"older runtimes leak WritableStreams on rejected close and " +
				"invalidate long-soak memory evidence",
		);
	}
}

/** Evidence-tool env parsing fails closed: a typo'd knob must abort, not
 * silently disable the guard it configures. */
function requireNumberEnv(name: string, fallback: number): number {
	const raw = process.env[name];
	if (raw === undefined || raw === "") return fallback;
	const value = Number(raw);
	if (!Number.isFinite(value) || value < 0) {
		throw new Error(
			`${name}=${JSON.stringify(raw)} is not a non-negative number`,
		);
	}
	return value;
}
// Return the native allocator's MADV_FREE'd arenas to the OS periodically
// during the long main-load stretch. The charged-memory metric (Rss minus
// LazyFree) already excludes those pages, but the kernel OOM-killer counts
// raw RSS, so on a memory-constrained host a many-hour run grows raw RSS
// unboundedly and is OOM-killed even though its charged footprint is flat.
// This is the same releaseNativeMemory() a long-running production server
// should call periodically; the phase-boundary relief only fires at the
// sparse phase edges. Env-tunable, off when set to 0.
const RELIEF_INTERVAL_MS = Number(
	process.env.SOAK_RELIEF_INTERVAL_MS ?? String(5 * 60_000),
);
const CHILD_EXIT_GRACE_MS = Math.max(
	1,
	parseInt(process.env.SOAK_CHILD_EXIT_GRACE_MS ?? "10000", 10),
);
const CHILD_OUTPUT_DRAIN_MS = Math.max(
	1,
	parseInt(process.env.SOAK_CHILD_OUTPUT_DRAIN_MS ?? "5000", 10),
);
const CHILD_OUTPUT_LIMIT_BYTES = Math.max(
	1024,
	parseInt(process.env.SOAK_CHILD_OUTPUT_LIMIT_BYTES ?? `${1024 * 1024}`, 10),
);
const LOAD_IO_TIMEOUT_MS = Math.max(
	1_000,
	parseInt(process.env.SOAK_IO_TIMEOUT_MS ?? "5000", 10),
);
const SOCKET_RECOVERY_TOLERANCE = 1;
const FD_RECOVERY_TOLERANCE = 4;
const FD_RECOVERY_REL_TOLERANCE = 0.15;
const TASK_RECOVERY_TOLERANCE = 1;
const SESSION_RECOVERY_TOLERANCE = 2;
/** Post-churn recovery-window median vs steady-state. 0.25 (was 0.1):
 * closing ~200 churned QUIC connections on the 1-vCPU soak host bleeds
 * teardown into the window (observed medians 57 and 60 vs the 55 the old
 * tolerance allowed, with every post-window sample back at baseline and
 * run-final sessions at exactly 0). Latency is tolerated here; STUCK
 * sessions are caught deterministically by the run-final sessions==0
 * requirement, which is unchanged. */
const SESSION_RECOVERY_REL_TOLERANCE = 0.25;
const QUEUE_RECOVERY_TOLERANCE_BYTES = 64 * 1024;
// The soak harness shares the server's process, and its own bounded state —
// captured child stdout (SOAK_CHILD_OUTPUT_LIMIT_BYTES per load-client run),
// the sample series, phase records — legitimately accumulates on the JS heap.
// The absolute floor absorbs that documented overhead; a real leak grows far
// past it over a soak, and the 20% relative arm stays required too.
const HEAP_TREND_MIN_ABS_MB = 64;

const REQUIRED_LOAD_OPERATION_CLASSES = [
	"datagram-echo",
	"uni-echo",
	"bidi-echo",
	"stream-reset",
	"stop-sending",
] as const;
const REQUIRED_SEGMENT_OPERATION_CLASSES = [
	...REQUIRED_LOAD_OPERATION_CLASSES,
	"idle-peers",
	"overload",
	"reconnect-churn",
	"cert-rotation",
] as const;

type LoadOperationClass = (typeof REQUIRED_LOAD_OPERATION_CLASSES)[number];
type SegmentOperationClass =
	(typeof REQUIRED_SEGMENT_OPERATION_CLASSES)[number];
type OperationCounts<T extends string> = Record<T, number>;

type RuntimeSnapshot = {
	rssMb: number;
	/** OS-charged memory (see getChargedMb); rssMb stays raw for disclosure. */
	chargedMb: number;
	heapUsedMb: number;
	fd: number;
	sockets: number;
	sessionsActive: number;
	streamsActive: number;
	sessionTasksActive: number;
	streamTasksActive: number;
	queuedBytesGlobal: number;
};

type WebIncomingBidi = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
	[WT_RESET]?: (code?: number) => void;
	[WT_STOP_SENDING]?: (code?: number) => void;
};

type WebIncomingUni = ReadableStream<Uint8Array> & {
	[WT_STOP_SENDING]?: (code?: number) => void;
};

type ReaderDoneResult<T> = {
	done: true;
	value?: T;
};

type ReaderValueResult<T> = {
	done: false;
	value: T;
};

type ReaderResult<T> = ReaderDoneResult<T> | ReaderValueResult<T>;

const PROBE_PREFIX = "probe:";
const LOAD_PREFIX = "load:";
const PROBE_DATAGRAM_PREFIX = `${PROBE_PREFIX}datagram-echo:`;
const PROBE_UNI_ECHO_PREFIX = `${PROBE_PREFIX}uni-echo:`;
const PROBE_UNI_STOP_PREFIX = `${PROBE_PREFIX}uni-stop:`;
const PROBE_BIDI_ECHO_PREFIX = `${PROBE_PREFIX}bidi-echo:`;
const PROBE_BIDI_RESET_PREFIX = `${PROBE_PREFIX}bidi-reset:`;
const LOAD_UNI_PREFIX = `${LOAD_PREFIX}uni:`;
const LOAD_BIDI_PREFIX = `${LOAD_PREFIX}bidi:`;

export type Sample = {
	observation?: Observation;
	ts_ms: number;
	phase: string;
	rss: number;
	/** Raw RSS (what the OOM-killer sees); rss stays the charged metric. */
	rawRssMb?: number;
	heapUsedMb: number;
	fd: number;
	sockets: number;
	sessions: number;
	streams: number;
	sessionTasks: number;
	streamTasks: number;
	queued: number;
	/** Anonymous resident pages (Linux /proc/self/status RssAnon). */
	rssAnonMb?: number;
	/** Pages swapped out (Linux /proc/self/status VmSwap). RSS-based guards
	 * are blind to swapped pages, so trend rules gate on committedMb. */
	vmSwapMb?: number;
	/** rssAnonMb + vmSwapMb — bounded by the committed drift rule and the
	 * SOAK_COMMITTED_ABORT_MB breaker. */
	committedMb?: number;
	/** JSC heap capacity (>= heapUsed; committed JS heap). */
	heapCapacityMb?: number;
	/** Live JS object count. */
	objectCount?: number;
	/** Written-to private pages (smaps_rollup Private_Dirty): live data the
	 * process actually holds. Drift here = real allocations, not arena slack. */
	privateDirtyMb?: number;
	/** MADV_FREE'd pages still counted in Rss (smaps_rollup LazyFree): freed
	 * allocator arenas awaiting reclaim. Drift here = allocator retention. */
	lazyFreeMb?: number;
	/** Total anonymous mappings (smaps_rollup Anonymous). */
	anonymousMb?: number;
};

type LoadClientSummary = {
	accounting: SoakAccounting | null;
	name: string;
	startedAtMs: number;
	endedAtMs: number;
	durationMs: number;
	timedOut: boolean;
	exitCode: number;
	stdout: string;
	stderr: string;
	sessionsOk: number;
	sessionsErr: number;
	datagramsSent: number;
	datagramsErr: number;
	/** Echoed back to the load client; `datagramsSent` alone cannot show that
	 * the batched read path actually delivered what the server received. */
	datagramsReceived: number;
	streamsOpened: number;
	streamsErr: number;
	passLineSeen: boolean;
	requiredOperationClasses: LoadOperationClass[];
	observedOperationCounts: OperationCounts<LoadOperationClass>;
	observedReconnects: number;
};

type PhaseRecord = {
	name: string;
	startedAtMs: number;
	endedAtMs: number;
	pass: boolean;
	notes: string[];
	load?: LoadClientSummary;
	rotationFingerprint?: string;
};

type SoakTrendSummary = {
	pass: boolean;
	failures: string[];
	phaseMedians: Record<string, PhaseMedianSummary>;
	steadyState: PhaseMedianSummary | null;
};

type PhaseMedianSummary = {
	count: number;
	rssMb: number;
	heapUsedMb: number;
	fd: number;
	sockets: number;
	queuedBytes: number;
	sessionTasks: number;
	streamTasks: number;
	sessions: number;
	streams: number;
	rssSlopeMbPerHour: number;
	heapSlopeMbPerHour: number;
	fdSlopePerHour: number;
	socketSlopePerHour: number;
	queuedSlopeBytesPerHour: number;
	/** Median committed memory over the samples that carry it (Linux only);
	 * 0 when no sample in the window has committedMb. */
	committedMb: number;
	committedSlopeMbPerHour: number;
};

type ToolIdentity = {
	path: string;
	version: string;
};

/** Which tree produced the evidence. A dirty worktree means the artifact
 * cannot be bound to any commit, so H7 verification refuses it outright. */
export type SourceRecord = {
	head: string;
	dirty: boolean;
};

/** The dispatch identity, taken only from the Actions context. Local and
 * diagnostic runs legitimately have neither and record null. */
export type WorkflowSourceRecord = {
	ref: string | null;
	sha: string | null;
};

export type H7DeliveryRecord = {
	/** Raw `WEBTRANSPORT_DATAGRAM_BATCH`, before any parsing. */
	datagramBatchRequested: string | null;
	/** What the library resolved that request to, read from its own snapshot. */
	datagramBatchResolved: number;
	payloadDeliveryRequested: string | null;
	payloadDeliveryResolved: "arraybuffer" | "buffer-copy";
	diagnosticsEnabled: boolean;
	/** Null when diagnostics are off — the harness never turns them on to
	 * populate this field. */
	diagnostics: Record<string, number> | null;
	datagramsSent: number;
	datagramsReceived: number;
	deliveryRatio: number;
};

/** The configuration half of the delivery record: identical across every
 * segment of one campaign, so it belongs in the aggregate hash. The counters
 * are per-segment measurement and stay out of it. */
export type H7DeliveryConfig = Omit<
	H7DeliveryRecord,
	"diagnostics" | "datagramsSent" | "datagramsReceived" | "deliveryRatio"
>;

export type SegmentMetadata = {
	version: 1;
	status: "pass" | "fail";
	mode: "segment";
	/** Which OS memory metric the trend/recovery rules ran on. */
	memoryMetric: "phys-footprint" | "smaps-lazyfree" | "rss-fallback";
	repoRoot: string;
	segmentIndex: number;
	segmentCount: number;
	candidateCommit: string;
	actualCommit: string;
	candidateRef: string | null;
	seed: string;
	continuityTokenDigest: string;
	previousFinalHash: string | null;
	startedAtMs: number;
	endedAtMs: number;
	durationSeconds: number;
	runnerType: string;
	runnerMode: string;
	runnerProfile: string;
	source: SourceRecord;
	workflowSource: WorkflowSourceRecord;
	h7Delivery: H7DeliveryRecord;
	/** Debug/guard knobs active during the run — recorded so evidence readers
	 * can see measurement perturbation (heap-stats scans) and breaker config. */
	debugKnobs?: {
		heapDebug: boolean;
		heapDebugIntervalMs: number;
		committedAbortMb: number;
	};
	toolchain: {
		bun: string;
		rustc: string;
		cc: ToolIdentity;
		cxx: ToolIdentity;
	};
	rates: {
		sessions: number;
		datagramsPerSec: number;
		streamsPerSec: number;
	};
	requiredOperationClasses: SegmentOperationClass[];
	observedOperationCounts: OperationCounts<SegmentOperationClass>;
	thresholds: {
		maxSessionErrors: number;
		maxDatagramErrors: number;
		maxStreamErrors: number;
		rssTrendMaxRel: number;
		rssTrendMinAbsMb: number;
		rssCeilMb: number;
		maxGapMs: number;
	};
	phasePlan: {
		name: string;
		startOffsetMs: number;
		durationMs: number;
	}[];
	baselineMetrics: RuntimeSnapshot;
	mainLoad: LoadClientSummary;
	phaseRecords: PhaseRecord[];
	trend: SoakTrendSummary;
	finalMetrics: RuntimeSnapshot & {
		peakSessions: number;
		peakStreams: number;
	};
	samples: Sample[];
	initialStateHash: string;
	finalStateHash: string;
	segmentHash: string;
};

export type AggregateSummary = {
	mode: "aggregate";
	status: "pass";
	segmentCount: number;
	expectedSegmentCount: number;
	candidateCommit: string;
	seed: string;
	continuityTokenDigest: string;
	/** Campaign-invariant identity and configuration, carried up so the
	 * aggregate hash binds the workload that was actually run rather than just
	 * the chain of segment hashes. Every field here must agree across all
	 * segments or aggregation fails. */
	source: SourceRecord;
	workflowSource: WorkflowSourceRecord;
	runnerType: string;
	runnerMode: string;
	runnerProfile: string;
	rates: {
		sessions: number;
		datagramsPerSec: number;
		streamsPerSec: number;
	};
	thresholds: SegmentMetadata["thresholds"];
	debugKnobs: SegmentMetadata["debugKnobs"] | null;
	h7Delivery: H7DeliveryConfig;
	datagramsSent: number;
	datagramsReceived: number;
	deliveryRatio: number;
	toolchain: {
		bun: string;
		rustc: string;
		cc: ToolIdentity & { versionSha256?: string };
		cxx: ToolIdentity & { versionSha256?: string };
	};
	segments: {
		index: number;
		file: string;
		finalStateHash: string;
		startedAtMs: number;
		endedAtMs: number;
		status: string;
	}[];
	totalDurationSeconds: number;
	aggregateHash: string;
};

function canonicalize(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(canonicalize);
	if (value && typeof value === "object") {
		return Object.fromEntries(
			Object.entries(value as Record<string, unknown>)
				.sort(([a], [b]) => a.localeCompare(b))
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

function median(values: number[]): number {
	if (values.length === 0) return 0;
	const sorted = [...values].sort((a, b) => a - b);
	const mid = Math.floor(sorted.length / 2);
	return sorted.length % 2 === 0
		? ((sorted.at(mid - 1) ?? 0) + (sorted.at(mid) ?? 0)) / 2
		: (sorted.at(mid) ?? 0);
}

function zeroOperationCounts<T extends string>(
	keys: readonly T[],
): OperationCounts<T> {
	return Object.fromEntries(keys.map((key) => [key, 0])) as OperationCounts<T>;
}

function normalizeSegmentOperationCounts(
	value: Partial<Record<SegmentOperationClass, number>> | undefined,
): OperationCounts<SegmentOperationClass> {
	const normalized = zeroOperationCounts(REQUIRED_SEGMENT_OPERATION_CLASSES);
	for (const key of REQUIRED_SEGMENT_OPERATION_CLASSES) {
		const raw = value?.[key];
		normalized[key] = Number.isFinite(raw) ? Math.max(0, Number(raw)) : 0;
	}
	return normalized;
}

function slopePerHour(
	samples: Sample[],
	read: (sample: Sample) => number,
): number {
	if (samples.length < 2) return 0;
	const firstSample = samples[0];
	if (!firstSample) return 0;
	const xs = samples.map(
		(sample) => (sample.ts_ms - firstSample.ts_ms) / 3_600_000,
	);
	const ys = samples.map(read);
	const meanX = xs.reduce((sum, value) => sum + value, 0) / xs.length;
	const meanY = ys.reduce((sum, value) => sum + value, 0) / ys.length;
	let numerator = 0;
	let denominator = 0;
	for (const [index, x] of xs.entries()) {
		const y = ys[index];
		if (y === undefined) continue;
		const dx = x - meanX;
		numerator += dx * (y - meanY);
		denominator += dx * dx;
	}
	return denominator === 0 ? 0 : numerator / denominator;
}

function summarizeWindow(samples: Sample[]): PhaseMedianSummary {
	const committedSamples = samples.filter(
		(sample) => sample.committedMb !== undefined,
	);
	return {
		count: samples.length,
		rssMb: median(samples.map((sample) => sample.rss)),
		heapUsedMb: median(samples.map((sample) => sample.heapUsedMb)),
		fd: median(samples.map((sample) => sample.fd)),
		sockets: median(samples.map((sample) => sample.sockets)),
		queuedBytes: median(samples.map((sample) => sample.queued)),
		sessionTasks: median(samples.map((sample) => sample.sessionTasks)),
		streamTasks: median(samples.map((sample) => sample.streamTasks)),
		sessions: median(samples.map((sample) => sample.sessions)),
		streams: median(samples.map((sample) => sample.streams)),
		rssSlopeMbPerHour: slopePerHour(samples, (sample) => sample.rss),
		heapSlopeMbPerHour: slopePerHour(samples, (sample) => sample.heapUsedMb),
		fdSlopePerHour: slopePerHour(samples, (sample) => sample.fd),
		socketSlopePerHour: slopePerHour(samples, (sample) => sample.sockets),
		queuedSlopeBytesPerHour: slopePerHour(samples, (sample) => sample.queued),
		committedMb: median(
			committedSamples.map((sample) => sample.committedMb ?? 0),
		),
		committedSlopeMbPerHour: slopePerHour(
			committedSamples,
			(sample) => sample.committedMb ?? 0,
		),
	};
}

function filterWindow(
	samples: Sample[],
	startedAtMs: number,
	endedAtMs: number,
): Sample[] {
	return samples.filter(
		(sample) => sample.ts_ms >= startedAtMs && sample.ts_ms <= endedAtMs,
	);
}

function recoveryWindowForPhase(
	samples: Sample[],
	phase: PhaseRecord,
	nextPhase: PhaseRecord | undefined,
): Sample[] {
	const recoveryStart = phase.endedAtMs + 1;
	const recoveryEnd = Math.min(
		phase.endedAtMs +
			Math.max(60_000, Math.floor((phase.endedAtMs - phase.startedAtMs) / 2)),
		nextPhase ? nextPhase.startedAtMs - 1 : Number.POSITIVE_INFINITY,
	);
	if (Number.isFinite(recoveryEnd) && recoveryEnd >= recoveryStart) {
		const boundedWindow = filterWindow(samples, recoveryStart, recoveryEnd);
		if (boundedWindow.length > 0) return boundedWindow;
	}
	return [];
}

function recoveryUpperBound(
	baseline: number,
	absoluteTolerance: number,
	relativeTolerance: number,
): number {
	if (baseline <= 0) return absoluteTolerance;
	return Math.max(
		baseline + absoluteTolerance,
		baseline * (1 + relativeTolerance),
	);
}

function isPeriodic(sample: Sample) {
	return sample.observation === undefined || sample.observation === "periodic";
}
export function evaluateTrendAndRecovery(
	allSamples: Sample[],
	phaseRecords: PhaseRecord[],
	maxQueuedBytesGlobal: number,
	{
		rssCeilMb = RSS_CEIL_MB,
		rssTrendMaxRel = RSS_TREND_MAX_REL,
		rssTrendMinAbsMb = RSS_TREND_MIN_ABS_MB,
	} = {},
): SoakTrendSummary {
	const failures: string[] = [];
	const live = allSamples.filter((s) => s.observation !== "drain");
	const samples = live.filter(isPeriodic);
	if (samples.length === 0) {
		failures.push("no samples collected");
		return { pass: false, failures, phaseMedians: {}, steadyState: null };
	}

	const fallbackSteadyCount = Math.max(3, Math.floor(samples.length / 5));
	const steadyStatePhase = phaseRecords.find(
		(phase) => phase.name === "steady-state",
	);
	const steadyStateSamples = steadyStatePhase
		? filterWindow(
				samples,
				steadyStatePhase.startedAtMs,
				steadyStatePhase.endedAtMs,
			)
		: samples.slice(0, Math.min(fallbackSteadyCount, samples.length));
	const steadyState = summarizeWindow(steadyStateSamples);
	const phaseMedians: Record<string, PhaseMedianSummary> = {
		steady: steadyState,
	};
	if (steadyStatePhase) {
		phaseMedians["steady-state"] = steadyState;
	}

	const tailCount = Math.max(3, Math.floor(samples.length / 5));
	const tailWindow = samples.slice(
		Math.max(0, samples.length - Math.min(tailCount, samples.length)),
	);
	const tailSummary = summarizeWindow(tailWindow);
	phaseMedians.tail = tailSummary;

	const peakRss = allSamples.reduce(
		(peak, sample) => Math.max(peak, sample.rss),
		0,
	);
	if (peakRss > rssCeilMb) {
		failures.push(
			`peak charged memory (${MEMORY_METRIC}) ${peakRss.toFixed(1)}MB exceeded ceiling ${rssCeilMb.toFixed(0)}MB`,
		);
	}

	// Drift is measured from the WARM middle third of the run, not the first
	// phase window: early slots still page in code and grow allocator arenas
	// toward their working set (the same cold contamination the
	// rss-cycle-repeat warmup cycle excludes). A genuine leak keeps growing
	// past the warm plateau and still fails against this reference.
	const warmStart = Math.floor(samples.length / 3);
	const warmEnd = Math.floor((samples.length * 2) / 3);
	const warmWindow = samples.slice(warmStart, warmEnd);
	const warmReference =
		warmWindow.length > 0 ? summarizeWindow(warmWindow) : steadyState;
	phaseMedians["warm-reference"] = warmReference;
	if (
		warmReference.rssMb > 0 &&
		tailSummary.rssMb - warmReference.rssMb > rssTrendMinAbsMb &&
		tailSummary.rssMb > warmReference.rssMb * (1 + rssTrendMaxRel)
	) {
		failures.push(
			`charged memory (${MEMORY_METRIC}) drift ${warmReference.rssMb.toFixed(1)}MB -> ${tailSummary.rssMb.toFixed(1)}MB exceeded ${(
				rssTrendMaxRel * 100
			).toFixed(0)}% and ${rssTrendMinAbsMb.toFixed(0)}MB (warm reference)`,
		);
	}
	if (
		warmReference.heapUsedMb > 0 &&
		tailSummary.heapUsedMb - warmReference.heapUsedMb > HEAP_TREND_MIN_ABS_MB &&
		tailSummary.heapUsedMb > warmReference.heapUsedMb * (1 + rssTrendMaxRel)
	) {
		failures.push(
			`heap drift ${warmReference.heapUsedMb.toFixed(1)}MB -> ${tailSummary.heapUsedMb.toFixed(1)}MB exceeded ${(
				rssTrendMaxRel * 100
			).toFixed(
				0,
			)}% and ${HEAP_TREND_MIN_ABS_MB.toFixed(0)}MB (warm reference)`,
		);
	}
	// Committed memory (RssAnon+VmSwap) is the number the OOM-killer's world
	// actually bounds. The charged/rss rules alone are swap-blind: a run once
	// grew ~3.5GB committed while sampled RSS stayed flat because the kernel
	// swapped cold pages as fast as they accumulated.
	if (
		warmReference.committedMb > 0 &&
		tailSummary.committedMb - warmReference.committedMb > rssTrendMinAbsMb &&
		tailSummary.committedMb > warmReference.committedMb * (1 + rssTrendMaxRel)
	) {
		failures.push(
			`committed memory drift ${warmReference.committedMb.toFixed(1)}MB -> ${tailSummary.committedMb.toFixed(1)}MB exceeded ${(
				rssTrendMaxRel * 100
			).toFixed(0)}% and ${rssTrendMinAbsMb.toFixed(0)}MB (warm reference)`,
		);
	}

	if (
		steadyState.fd > 0 &&
		steadyState.fdSlopePerHour > steadyState.fd * 0.15
	) {
		failures.push(
			`FD slope ${steadyState.fdSlopePerHour.toFixed(2)}/h exceeded steady-state guard`,
		);
	}
	if (steadyState.queuedSlopeBytesPerHour > maxQueuedBytesGlobal * 0.05) {
		failures.push(
			`queued byte slope ${steadyState.queuedSlopeBytesPerHour.toFixed(0)}/h exceeded guard`,
		);
	}

	for (const [index, phase] of phaseRecords.entries()) {
		const phaseWindow = filterWindow(live, phase.startedAtMs, phase.endedAtMs);
		phaseMedians[phase.name] = summarizeWindow(phaseWindow);
		const recoveryWindow = recoveryWindowForPhase(
			live,
			phase,
			phaseRecords[index + 1],
		);
		if (!phaseWindow.length)
			failures.push(`phase ${phase.name} missing observation`);
		if (!recoveryWindow.length)
			failures.push(`phase ${phase.name} missing recovery observation`);
		const recovery = summarizeWindow(recoveryWindow);
		phaseMedians[`${phase.name}:recovery`] = recovery;
		if (!phase.pass)
			failures.push(
				`phase ${phase.name} reported failure: ${phase.notes.join("; ")}`,
			);
		if (recovery.queuedBytes > steadyState.queuedBytes + 4 * 1024 * 1024) {
			failures.push(
				`phase ${phase.name} left queued bytes at ${recovery.queuedBytes}, baseline ${steadyState.queuedBytes}`,
			);
		}
		if (
			recovery.fd >
			recoveryUpperBound(
				steadyState.fd,
				FD_RECOVERY_TOLERANCE,
				FD_RECOVERY_REL_TOLERANCE,
			)
		) {
			failures.push(
				`phase ${phase.name} recovery fd ${recovery.fd} stayed above baseline ${steadyState.fd}`,
			);
		}
		if (
			recovery.sessions >
			recoveryUpperBound(
				steadyState.sessions,
				SESSION_RECOVERY_TOLERANCE,
				SESSION_RECOVERY_REL_TOLERANCE,
			)
		) {
			failures.push(
				`phase ${phase.name} recovery sessions ${recovery.sessions} stayed above baseline ${steadyState.sessions}`,
			);
		}
		// No per-phase stream-recovery rule: streams are transient by design
		// and the main load churns them for the whole soak (observed recovery
		// medians ranged 2..83 across identical runs purely from drain-latency
		// timing). Stuck streams are caught by the run-final requirement that
		// streamsActive reaches exactly 0 and by the streamTasks rules below.
		if (
			recovery.sessionTasks >
			Math.max(steadyState.sessionTasks * 1.5, steadyState.sessionTasks + 5)
		) {
			failures.push(
				`phase ${phase.name} left session tasks elevated (${recovery.sessionTasks} vs ${steadyState.sessionTasks})`,
			);
		}
		if (
			recovery.streamTasks >
			Math.max(steadyState.streamTasks * 1.5, steadyState.streamTasks + 5)
		) {
			failures.push(
				`phase ${phase.name} left stream tasks elevated (${recovery.streamTasks} vs ${steadyState.streamTasks})`,
			);
		}
		// Per-phase MEMORY recovery rules were removed deliberately: transient
		// charged/heap elevation right after a burst is expected (allocator
		// arenas return on their own schedule; mi_collect is per-thread), and
		// persistent growth is exactly what the whole-run drift rule above
		// already fails on. The per-phase rules below stay for STRUCTURAL
		// counters, whose recovery must be prompt and exact.
		if (
			recovery.sockets >
			recoveryUpperBound(
				steadyState.sockets,
				SOCKET_RECOVERY_TOLERANCE,
				steadyState.sockets === 0 ? 0 : 1,
			)
		) {
			failures.push(
				`phase ${phase.name} recovery sockets ${recovery.sockets} stayed above baseline ${steadyState.sockets}`,
			);
		}
	}

	return {
		pass: failures.length === 0,
		failures,
		phaseMedians,
		steadyState,
	};
}

type SoakAccounting = {
	sessions: number;
	suites: number;
	probeSends: number;
	refusedStreams: number;
	datagramAttempts: number;
	datagramSuccesses: number;
	datagramFailures: number;
	streamAttempts: number;
	streamSuccesses: number;
	streamFailures: number;
	loadStreams: number;
};

// Keep failed children available for diagnostics. A successful child must
// have one complete, unambiguous transcript, both live and after resealing.
function parseSoakTranscript(stdout: string) {
	if (typeof stdout !== "string") return null;
	const lines = stdout.replace(/\r?\n$/, "").split(/\r?\n/);
	if (lines.length !== 12 || lines[11] !== "load-client: PASS") return null;
	if (
		lines[0] !== "load-client: arrival=uniform tick_hz=64 latency_stamp=false"
	)
		return null;
	const header =
		/^load-client: mode=(load|reconnect) url=\S+ sessions=(\d+) duration=(\d+)s datagrams\/s=(\d+) streams\/s=(\d+) payload_bytes=0 hold_ms=1000 skip_probes=false budgets\(session=(\d+), datagram=(\d+), stream=(\d+)\)$/.exec(
			lines[1] ?? "",
		);
	if (!header) return null;
	const mode = header[1];
	if (!Number(header[2]) || !Number(header[3])) return null;
	const summaryLine = lines[2] ?? "";
	if (!summaryLine.startsWith("load-client: summary ")) return null;
	let summary: {
		observedOperationCounts?: Partial<OperationCounts<LoadOperationClass>>;
		observedReconnects?: number;
	};
	try {
		summary = JSON.parse(summaryLine.slice("load-client: summary ".length));
	} catch {
		return null;
	}
	const observed = summary?.observedOperationCounts;
	const observedReconnects = summary?.observedReconnects;
	if (typeof observedReconnects !== "number") return null;
	const observedOperationCounts = Object.fromEntries(
		REQUIRED_LOAD_OPERATION_CLASSES.map((key) => [key, observed?.[key]]),
	) as OperationCounts<LoadOperationClass>;
	const sessions = /^load-client: sessions ok=(\d+) err=(\d+)$/.exec(
		lines[3] ?? "",
	);
	const skipped = /^load-client: skipped ticks=(\d+)$/.exec(lines[4] ?? "");
	const clock =
		/^load-client: clock expired=(\d+) late=(\d+) maxLagNs=(\d+) maxSubmitNs=(\d+)$/.exec(
			lines[5] ?? "",
		);
	const sent = /^load-client: datagrams sent=(\d+) err=(\d+)$/.exec(
		lines[6] ?? "",
	);
	const received =
		/^load-client: datagrams received=(\d+) bytes tx=0 rx=(\d+)$/.exec(
			lines[7] ?? "",
		);
	const streams = /^load-client: streams opened=(\d+) err=(\d+)$/.exec(
		lines[8] ?? "",
	);
	const load = /^load-client: load streams opened=(\d+)$/.exec(lines[9] ?? "");
	const totals =
		/^load-client: accounting sessions=(\d+) suites=(\d+) probeSends=(\d+) refusedStreams=(\d+) datagrams=(\d+)\/(\d+)\/(\d+) streams=(\d+)\/(\d+)\/(\d+)$/.exec(
			lines[10] ?? "",
		);
	if (
		!sessions ||
		!skipped ||
		!clock ||
		!sent ||
		!received ||
		!streams ||
		!load ||
		!totals
	)
		return null;
	const numeric = [
		...header.slice(2),
		...[
			sessions,
			skipped,
			clock,
			sent,
			received,
			streams,
			load,
			totals,
		].flatMap((m) => m.slice(1)),
	];
	if (
		numeric.some(
			(text) =>
				!Number.isSafeInteger(Number(text)) || String(Number(text)) !== text,
		)
	)
		return null;
	if (
		![observedReconnects, ...Object.values(observedOperationCounts)].every(
			(n) => Number.isSafeInteger(n) && n >= 0,
		)
	)
		return null;
	const requiredOperationClasses = [...REQUIRED_LOAD_OPERATION_CLASSES];
	const datagramsReceived = Number(received[1]);
	if (
		summaryLine !==
		"load-client: summary " +
			JSON.stringify({
				mode,
				requiredOperationClasses,
				observedOperationCounts,
				observedReconnects,
				datagramsReceived,
				datagramBytesSent: 0,
				datagramBytesReceived: Number(received[2]),
			})
	)
		return null;
	const accounting: SoakAccounting = {
		sessions: Number(totals[1]),
		suites: Number(totals[2]),
		probeSends: Number(totals[3]),
		refusedStreams: Number(totals[4]),
		datagramAttempts: Number(totals[5]),
		datagramSuccesses: Number(totals[6]),
		datagramFailures: Number(totals[7]),
		streamAttempts: Number(totals[8]),
		streamSuccesses: Number(totals[9]),
		streamFailures: Number(totals[10]),
		loadStreams: Number(load[1]),
	};
	const sessionsOk = Number(sessions[1]),
		sessionsErr = Number(sessions[2]);
	const datagramsErr = Number(sent[2]),
		streamsErr = Number(streams[2]);
	if (
		(mode === "load" &&
			(accounting.sessions !== Number(header[2]) ||
				observedReconnects !== 0)) ||
		(mode === "reconnect" &&
			(observedReconnects <= 0 ||
				observedReconnects >= sessionsOk ||
				sessionsOk - observedReconnects > Number(header[2]))) ||
		sessionsErr > Number(header[6]) ||
		datagramsErr > Number(header[7]) ||
		streamsErr > Number(header[8])
	)
		return null;
	return {
		sessionsOk,
		sessionsErr,
		datagramsSent: Number(sent[1]),
		datagramsErr,
		datagramsReceived,
		streamsOpened: Number(streams[1]),
		streamsErr,
		requiredOperationClasses,
		observedOperationCounts,
		observedReconnects,
		accounting,
	};
}

function terminalAccounting(
	load: LoadClientSummary,
	streamLimit: number,
): boolean {
	const raw = parseSoakTranscript(load.stdout);
	if (!raw || !load.accounting) return false;
	for (const key of Object.keys(raw) as (keyof typeof raw)[]) {
		if (load[key] === undefined || sha256Hex(load[key]) !== sha256Hex(raw[key]))
			return false;
	}
	const a = raw.accounting;
	const {
		sessionsOk,
		sessionsErr,
		datagramsSent,
		datagramsErr,
		streamsOpened,
		streamsErr,
		observedOperationCounts: counts,
	} = raw;
	if (
		!sessionsOk ||
		a.sessions !== sessionsOk + sessionsErr ||
		a.suites > a.sessions ||
		a.refusedStreams > a.suites - sessionsOk ||
		Object.values(counts).some((n) => n > a.suites)
	)
		return false;
	const echoed = counts["datagram-echo"];
	if (
		!a.datagramAttempts ||
		a.datagramAttempts !== a.datagramSuccesses + a.datagramFailures ||
		a.datagramFailures !== datagramsErr ||
		a.probeSends < echoed ||
		a.probeSends > a.suites ||
		a.datagramSuccesses !== datagramsSent - a.probeSends + echoed ||
		raw.datagramsReceived > datagramsSent - echoed ||
		a.datagramFailures < a.suites - echoed ||
		a.datagramFailures / a.datagramAttempts > 0.05
	)
		return false;
	const probeSuccess =
		counts["uni-echo"] +
		counts["bidi-echo"] +
		counts["stream-reset"] +
		counts["stop-sending"];
	const probeAttempts = a.suites * 4;
	const probeOpened = streamsOpened - a.loadStreams;
	if (
		!a.streamAttempts ||
		a.streamAttempts !== a.streamSuccesses + a.streamFailures ||
		a.streamFailures !== streamsErr + a.refusedStreams ||
		probeOpened < probeSuccess ||
		probeOpened > probeAttempts ||
		a.streamAttempts < probeAttempts ||
		a.loadStreams > a.streamAttempts - probeAttempts ||
		a.streamSuccesses < probeSuccess ||
		a.streamSuccesses - probeSuccess > a.loadStreams ||
		a.streamFailures / a.streamAttempts > streamLimit
	)
		return false;
	return true;
}

function summarizeLoadClient(
	name: string,
	startedAtMs: number,
	endedAtMs: number,
	exitCode: number,
	timedOut: boolean,
	stdout: string,
	stderr: string,
): LoadClientSummary {
	const report = parseSoakTranscript(stdout);
	return {
		name,
		startedAtMs,
		endedAtMs,
		durationMs: endedAtMs - startedAtMs,
		timedOut,
		exitCode,
		stdout,
		stderr,
		passLineSeen: report !== null,
		...(report ?? {
			accounting: null,
			sessionsOk: 0,
			sessionsErr: 0,
			datagramsSent: 0,
			datagramsErr: 0,
			datagramsReceived: 0,
			streamsOpened: 0,
			streamsErr: 0,
			requiredOperationClasses: [...REQUIRED_LOAD_OPERATION_CLASSES],
			observedOperationCounts: zeroOperationCounts(
				REQUIRED_LOAD_OPERATION_CLASSES,
			),
			observedReconnects: 0,
		}),
	};
}

/** Peer-initiated stream teardown codes that are normal load churn. */
function isExpectedStreamTeardown(error: unknown): boolean {
	const code = (error as { code?: string } | null)?.code;
	return (
		code === "E_STOP_SENDING" ||
		code === "E_STREAM_RESET" ||
		code === "E_SESSION_CLOSED"
	);
}

function assertLoadSlo(
	summary: LoadClientSummary,
	notes: string[],
	options: { streamErrorRateLimit?: number } = {},
): boolean {
	const totalSessions = summary.sessionsOk + summary.sessionsErr;
	const sessionErrorRate =
		totalSessions > 0 ? summary.sessionsErr / totalSessions : 1;
	const datagramDenominator = Math.max(
		summary.datagramsSent + summary.datagramsErr,
		1,
	);
	const datagramErrorRate = summary.datagramsErr / datagramDenominator;
	const streamDenominator = Math.max(
		summary.streamsOpened + summary.streamsErr,
		1,
	);
	const streamErrorRate = summary.streamsErr / streamDenominator;

	let pass = true;
	if (summary.exitCode !== 0) {
		notes.push(`${summary.name} exited ${summary.exitCode}`);
		pass = false;
	}
	if (summary.timedOut) {
		notes.push(`${summary.name} timed out`);
		pass = false;
	}
	if (!summary.passLineSeen) {
		notes.push(`${summary.name} missing PASS line`);
		pass = false;
	}
	if (sessionErrorRate > 0.1) {
		notes.push(
			`${summary.name} session error rate ${(sessionErrorRate * 100).toFixed(2)}% > 10%`,
		);
		pass = false;
	}
	if (datagramErrorRate > 0.05) {
		notes.push(
			`${summary.name} datagram error rate ${(datagramErrorRate * 100).toFixed(2)}% > 5%`,
		);
		pass = false;
	}
	const streamErrorRateLimit = options.streamErrorRateLimit ?? 0.05;
	if (!terminalAccounting(summary, streamErrorRateLimit)) {
		notes.push(
			summary.name +
				" missing or inconsistent terminal accounting or excessive operation errors",
		);
		pass = false;
	}
	if (streamErrorRate > streamErrorRateLimit) {
		notes.push(
			`${summary.name} stream error rate ${(streamErrorRate * 100).toFixed(2)}% > ${(streamErrorRateLimit * 100).toFixed(0)}%`,
		);
		pass = false;
	}
	for (const operationClass of summary.requiredOperationClasses) {
		if ((summary.observedOperationCounts[operationClass] ?? 0) <= 0) {
			notes.push(
				`${summary.name} missing required operation class ${operationClass}`,
			);
			pass = false;
		}
	}
	return pass;
}

function assertReconnectChurnSlo(
	summary: LoadClientSummary,
	notes: string[],
): boolean {
	const pass = assertLoadSlo(summary, notes);
	if (summary.observedReconnects <= 0) {
		notes.push(`${summary.name} observed zero reconnects`);
		return false;
	}
	return pass;
}

function readToolVersion(command: string, args: string[]): string {
	try {
		return execFileSync(command, args, { encoding: "utf8" }).trim();
	} catch {
		return "unknown";
	}
}

function compilerIdentity(command: string): ToolIdentity {
	const discovered = execFileSync("which", [command], {
		encoding: "utf8",
	}).trim();
	if (!discovered) throw new Error(`compiler ${command} was not found on PATH`);
	const path = realpathSync(discovered);
	const version = execFileSync(path, ["--version"], {
		encoding: "utf8",
	}).trim();
	if (!version) throw new Error(`compiler ${path} returned an empty version`);
	return { path, version };
}

function gitCommit(): string {
	try {
		return execFileSync("git", ["rev-parse", "HEAD"], {
			encoding: "utf8",
		}).trim();
	} catch {
		return "unknown";
	}
}

/** Fails closed: a tree whose state cannot be read is treated as dirty, so an
 * unreadable checkout can never masquerade as clean evidence. */
function gitTreeDirty(): boolean {
	try {
		return (
			execFileSync("git", ["status", "--porcelain"], {
				encoding: "utf8",
			}).trim().length > 0
		);
	} catch {
		return true;
	}
}

/** Both delivery knobs come from the library's own resolved snapshot; the
 * harness never re-parses `WEBTRANSPORT_DATAGRAM_BATCH` itself. */
export function resolveH7Delivery(
	mainLoad: Pick<LoadClientSummary, "datagramsSent" | "datagramsReceived">,
): H7DeliveryRecord {
	const testing = __TESTING__ as unknown as {
		datagramBatchConfigForTests: () => {
			batchSize: number;
			diagnosticsEnabled: boolean;
		};
		datagramBatchDiagnosticsSnapshotForTests: () => Record<string, number>;
		nativePayloadDeliveryModeForTests: () => string | undefined;
	};
	const config = testing.datagramBatchConfigForTests();
	const mode = testing.nativePayloadDeliveryModeForTests();
	if (mode !== "arraybuffer" && mode !== "buffer-copy") {
		throw new Error(
			`native payload delivery mode ${JSON.stringify(mode)} is not a known mode`,
		);
	}
	const sent = mainLoad.datagramsSent;
	const received = mainLoad.datagramsReceived;
	return {
		datagramBatchRequested: process.env.WEBTRANSPORT_DATAGRAM_BATCH ?? null,
		datagramBatchResolved: config.batchSize,
		payloadDeliveryRequested: process.env.WEBTRANSPORT_PAYLOAD_DELIVERY ?? null,
		payloadDeliveryResolved: mode,
		diagnosticsEnabled: config.diagnosticsEnabled,
		diagnostics: config.diagnosticsEnabled
			? testing.datagramBatchDiagnosticsSnapshotForTests()
			: null,
		datagramsSent: sent,
		datagramsReceived: received,
		deliveryRatio: sent > 0 ? received / sent : 0,
	};
}

function ensureDirectory(path: string): void {
	mkdirSync(resolve(path), { recursive: true });
}

function listSegmentFiles(paths: string[]): string[] {
	const resolved: string[] = [];
	for (const input of paths) {
		const full = resolve(input);
		if (!existsSync(full)) continue;
		const stats = statSync(full);
		if (stats.isDirectory()) {
			for (const entry of readdirSync(full)) {
				if (extname(entry) !== ".json") continue;
				resolved.push(join(full, entry));
			}
		} else if (stats.isFile() && extname(full) === ".json") {
			resolved.push(full);
		}
	}
	return [...new Set(resolved)].sort();
}

/** The delivery record's configuration half, with the counters stripped. */
function h7DeliveryConfig(record: H7DeliveryRecord): H7DeliveryConfig {
	return {
		datagramBatchRequested: record.datagramBatchRequested,
		datagramBatchResolved: record.datagramBatchResolved,
		payloadDeliveryRequested: record.payloadDeliveryRequested,
		payloadDeliveryResolved: record.payloadDeliveryResolved,
		diagnosticsEnabled: record.diagnosticsEnabled,
	};
}

function validateDeliveryRecord(segment: SegmentMetadata): void {
	const delivery = segment.h7Delivery;
	const label = `segment ${segment.segmentIndex}`;
	if (!delivery || typeof delivery !== "object") {
		throw new Error(`${label} is missing its h7Delivery record`);
	}
	if (!Number.isInteger(delivery.datagramBatchResolved)) {
		throw new Error(`${label} has a non-integer resolved datagram batch`);
	}
	if (
		delivery.payloadDeliveryResolved !== "arraybuffer" &&
		delivery.payloadDeliveryResolved !== "buffer-copy"
	) {
		throw new Error(`${label} has an unknown resolved payload delivery mode`);
	}
	if (typeof delivery.diagnosticsEnabled !== "boolean") {
		throw new Error(`${label} did not record whether diagnostics were on`);
	}
	if (!delivery.diagnosticsEnabled && delivery.diagnostics !== null) {
		throw new Error(`${label} recorded diagnostics while reporting them off`);
	}
	// The hosted summary duplicates the main-load counts. A resealed segment
	// must not be able to claim traffic its load client never recorded.
	for (const field of ["datagramsSent", "datagramsReceived"] as const) {
		const value = delivery[field];
		if (!Number.isSafeInteger(value) || value < 0) {
			throw new Error(`${label} has invalid ${field}`);
		}
		if (segment.mainLoad?.[field] !== value) {
			throw new Error(`${label} ${field} disagrees with mainLoad`);
		}
	}
	// Each successful send can produce at most one echo in this workload.
	if (delivery.datagramsReceived > delivery.datagramsSent) {
		throw new Error(`${label} datagramsReceived exceeds datagramsSent`);
	}
	if (!Number.isFinite(delivery.deliveryRatio) || delivery.deliveryRatio < 0) {
		throw new Error(`${label} has a non-finite or negative deliveryRatio`);
	}
	const ratio =
		delivery.datagramsSent > 0
			? delivery.datagramsReceived / delivery.datagramsSent
			: 0;
	if (delivery.deliveryRatio !== ratio) {
		throw new Error(`${label} deliveryRatio disagrees with datagram counters`);
	}
}

function validateSegmentElapsed(segment: SegmentMetadata) {
	const { startedAtMs, endedAtMs, durationSeconds, mainLoad } = segment;
	const label = "segment " + segment.segmentIndex;
	if (
		!Number.isSafeInteger(durationSeconds) ||
		durationSeconds <= 0 ||
		!Number.isSafeInteger(durationSeconds * 1000)
	)
		throw Error(label + " invalid durationSeconds");
	if (
		![startedAtMs, endedAtMs, mainLoad?.startedAtMs, mainLoad?.endedAtMs].every(
			(t) => Number.isSafeInteger(t) && t >= 0,
		)
	)
		throw Error(label + " invalid interval timestamps");
	const declaredMs = durationSeconds * 1000;
	if (endedAtMs - startedAtMs < declaredMs)
		throw Error(label + " wall span is shorter than the declared duration");
	if (mainLoad.startedAtMs < startedAtMs || mainLoad.endedAtMs > endedAtMs)
		throw Error(label + " main load outside segment");
	const elapsed = mainLoad.endedAtMs - mainLoad.startedAtMs;
	if (mainLoad.durationMs !== elapsed)
		throw Error(label + " main load duration mismatch");
	if (elapsed < declaredMs)
		throw Error(label + " main load shorter than declared");
	if (
		mainLoad.timedOut !== false ||
		mainLoad.exitCode !== 0 ||
		mainLoad.passLineSeen !== true
	)
		throw Error(label + " main load did not complete successfully");
}

function verifyObservedLoad(
	load: LoadClientSummary,
	start: number,
	end: number,
	phase = "main",
) {
	const overload = phase === "overload";
	if (
		load.timedOut !== false ||
		load.passLineSeen !== true ||
		!Number.isSafeInteger(load.startedAtMs) ||
		!Number.isSafeInteger(load.endedAtMs) ||
		load.startedAtMs < start ||
		load.endedAtMs > end ||
		load.durationMs !== load.endedAtMs - load.startedAtMs ||
		load.durationMs <= 0
	)
		return false;
	const counters = [
		load.sessionsOk,
		load.sessionsErr,
		load.datagramsSent,
		load.datagramsReceived,
		load.datagramsErr,
		load.streamsOpened,
		load.streamsErr,
		load.observedReconnects,
	];
	if (
		!counters.every((n) => Number.isSafeInteger(n) && n >= 0) ||
		load.datagramsReceived > load.datagramsSent
	)
		throw new Error("failed soak child: " + phase + " invalid counter");
	if (
		load.requiredOperationClasses?.length !==
		REQUIRED_LOAD_OPERATION_CLASSES.length
	)
		return false;
	for (const key of REQUIRED_LOAD_OPERATION_CLASSES) {
		const count = load.observedOperationCounts?.[key];
		if (
			!load.requiredOperationClasses.includes(key) ||
			!Number.isSafeInteger(count) ||
			count <= 0
		)
			throw new Error(
				"failed soak child: " + phase + " invalid operation count for " + key,
			);
	}
	return assertLoadSlo(load, [], {
		streamErrorRateLimit: overload ? 0.6 : 0.05,
	});
}

function checkSoakMemoryPolicy(
	thresholds: Pick<
		SegmentMetadata["thresholds"],
		"rssCeilMb" | "rssTrendMaxRel" | "rssTrendMinAbsMb"
	>,
	sessions: number,
) {
	if (
		![
			thresholds.rssCeilMb,
			thresholds.rssTrendMaxRel,
			thresholds.rssTrendMinAbsMb,
		].every((n) => Number.isFinite(n) && n >= 0)
	)
		throw new Error("invalid soak trend thresholds");
	// Replaying with only the artifact's own thresholds would let a
	// correctly sealed record choose a more permissive grading policy.
	if (thresholds.rssTrendMaxRel > 0.3)
		throw new Error("soak relative drift allowance exceeds 30%");
	if (thresholds.rssTrendMinAbsMb > 32)
		throw new Error("soak absolute drift allowance exceeds 32 MiB");
	if (
		!Number.isSafeInteger(sessions) ||
		sessions <= 0 ||
		thresholds.rssCeilMb <= 0 ||
		thresholds.rssCeilMb > loadProportionalRssCeilMb(sessions)
	)
		throw new Error("invalid soak load-proportional ceiling");
}

// The reference binary prints the effective settings after CLI parsing.
// Rebuild each expected invocation from the persisted campaign, independently
// of the child output. A matching command alone does not establish throughput.
function verifySoakWorkload(segment: SegmentMetadata) {
	const {
		rates,
		thresholds,
		mainLoad,
		phasePlan: plan,
		phaseRecords: records,
	} = segment;
	const { sessions, datagramsPerSec: dg, streamsPerSec: st } = rates;
	if (
		![sessions, dg, st].every((n) => Number.isSafeInteger(n) && n >= 0) ||
		sessions === 0
	)
		throw Error("invalid soak workload rates");
	if (
		thresholds.maxSessionErrors !== Math.ceil(sessions * 0.5) ||
		thresholds.maxDatagramErrors !== MAX_DATAGRAM_ERRORS ||
		thresholds.maxStreamErrors !== MAX_STREAM_ERRORS
	)
		throw Error("soak workload count budgets disagree");
	const port = / url=https:\/\/127\.0\.0\.1:([1-9]\d{0,4}) /.exec(
		mainLoad.stdout.split(/\r?\n/)[1] ?? "",
	)?.[1];
	if (!port || Number(port) > 65535) throw Error("invalid main soak endpoint");
	const check = (
		load: LoadClientSummary | undefined,
		name: string,
		seconds: number,
		clients: number,
		datagrams: number,
		streams: number,
		sessBudget: number,
		dgBudget: number,
		stBudget: number,
	) => {
		if (!load || load.name !== name)
			throw Error("wrong soak child role: " + name);
		// validateSegmentElapsed checks the main load for every segment.
		if (load !== mainLoad && load.durationMs < seconds * 1000)
			throw Error("truncated soak workload: " + name);
		const mode = name === "soak-reconnect" ? "reconnect" : "load";
		const expected = `load-client: mode=${mode} url=https://127.0.0.1:${port} sessions=${clients} duration=${seconds}s datagrams/s=${datagrams} streams/s=${streams} payload_bytes=0 hold_ms=1000 skip_probes=false budgets(session=${sessBudget}, datagram=${dgBudget}, stream=${stBudget})`;
		if (load.stdout.split(/\r?\n/)[1] !== expected)
			throw Error("wrong soak invocation: " + name);
	};
	check(
		mainLoad,
		"soak-main",
		segment.durationSeconds,
		sessions,
		dg,
		st,
		thresholds.maxSessionErrors,
		thresholds.maxDatagramErrors,
		thresholds.maxStreamErrors,
	);
	// SOAK_PHASE_SLOT_MS may increase the minimum, even beyond short main runs.
	// A replay machine's local environment cannot rewrite a recorded plan.
	const slot = plan[0]?.durationMs ?? 0;
	if (
		!Number.isSafeInteger(slot) ||
		slot < Math.max(5000, Math.floor((segment.durationSeconds * 1000) / 12))
	)
		throw Error("invalid soak phase slot");
	const seconds = Math.floor(slot / 1000);
	for (const [index, phase] of records.entries()) {
		const row = plan[index];
		const offset = (index * 2 + 1) * slot;
		if (!row || row.durationMs !== slot || row.startOffsetMs !== offset)
			throw Error("invalid soak plan timing: " + phase.name);
		if (phase.startedAtMs - segment.startedAtMs < offset)
			throw Error("premature soak phase: " + phase.name);
		switch (phase.name) {
			case "steady-state":
				if (
					phase.load !== undefined ||
					phase.endedAtMs - phase.startedAtMs < Math.min(slot, 90000)
				)
					throw Error("invalid steady-state window");
				break;
			case "overload": {
				const count = Math.max(50, Math.floor(sessions * 0.6));
				const rate = Math.max(st * 2, 10);
				check(
					phase.load,
					"soak-overload",
					seconds,
					count,
					Math.max(dg * 2, 1000),
					rate,
					Math.ceil(count * 0.6),
					MAX_DATAGRAM_ERRORS * 2,
					Math.ceil(count * rate * seconds * 0.6),
				);
				break;
			}
			case "idle-peers":
				check(
					phase.load,
					"soak-idle",
					seconds,
					Math.max(20, Math.floor(sessions * 0.2)),
					0,
					0,
					Math.max(5, Math.ceil(sessions * 0.1)),
					0,
					0,
				);
				break;
			case "reconnect-churn": {
				const count = Math.max(40, Math.floor(sessions * 0.35));
				// Reconnect mode prints the load client's default rates but runs probe suites only.
				check(
					phase.load,
					"soak-reconnect",
					seconds,
					count,
					1000,
					10,
					Math.ceil(count * 0.4),
					MAX_DATAGRAM_ERRORS,
					MAX_STREAM_ERRORS,
				);
				break;
			}
			case "cert-rotation": {
				const count = Math.max(30, Math.floor(sessions * 0.25));
				check(
					phase.load,
					"soak-post-rotation",
					seconds,
					count,
					Math.max(50, Math.floor(dg * 0.4)),
					Math.max(1, Math.floor(st * 0.5)),
					Math.ceil(count * 0.4),
					MAX_DATAGRAM_ERRORS,
					MAX_STREAM_ERRORS,
				);
				break;
			}
		}
	}
}

function verifyPhaseEvidence(segment: SegmentMetadata) {
	const {
		phasePlan: plan,
		phaseRecords: records,
		mainLoad,
		thresholds,
		samples,
	} = segment;
	const expected = [
		"steady-state",
		"overload",
		"idle-peers",
		"reconnect-churn",
		"cert-rotation",
	];
	if (plan?.length !== expected.length || records?.length !== expected.length)
		throw new Error("incomplete soak phase list");
	let previous = segment.startedAtMs;
	for (const [index, name] of expected.entries()) {
		const phase = records[index];
		if (!phase || phase.name !== name || plan[index]?.name !== name)
			throw new Error("soak phase order mismatch");
		if (phase.pass !== true)
			throw new Error("soak phase reported failure: " + name);
		if (
			!Number.isSafeInteger(phase.startedAtMs) ||
			!Number.isSafeInteger(phase.endedAtMs) ||
			phase.startedAtMs < previous ||
			phase.endedAtMs <= phase.startedAtMs ||
			phase.endedAtMs > segment.endedAtMs
		)
			throw new Error("invalid soak phase interval: " + name);
		previous = phase.endedAtMs;
		if (name === "steady-state") continue;
		const load = phase.load;
		if (
			!load ||
			!verifyObservedLoad(load, phase.startedAtMs, phase.endedAtMs, name)
		)
			throw new Error("failed soak child: " + name);
		if (
			name === "cert-rotation" &&
			!/^[0-9a-f]{64}$/.test(phase.rotationFingerprint ?? "")
		)
			throw new Error("invalid rotation fingerprint");
	}
	const counts = computeSegmentObservedOperationCounts(mainLoad, records);
	for (const key of REQUIRED_SEGMENT_OPERATION_CLASSES) {
		if (counts[key] !== segment.observedOperationCounts[key])
			throw new Error("soak operation count differs from source: " + key);
	}
	if (mainLoad.datagramsSent === 0)
		throw new Error("segment recorded no datagrams sent");
	if (!verifyObservedLoad(mainLoad, segment.startedAtMs, segment.endedAtMs))
		throw new Error("main load failed its SLO");
	checkSoakMemoryPolicy(thresholds, segment.rates?.sessions);
	verifySoakWorkload(segment);
	let last = segment.startedAtMs;
	for (const { ts_ms: time } of samples) {
		if (!Number.isSafeInteger(time) || time < last || time > segment.endedAtMs)
			throw new Error("invalid sample chronology");
		last = time;
	}
	const trend = evaluateTrendAndRecovery(
		samples,
		records,
		DEFAULT_LIMITS.maxQueuedBytesGlobal,
		thresholds,
	);
	if (!trend.pass)
		throw new Error("soak trend replay failed: " + trend.failures.join("; "));
	if (sha256Hex(trend) !== sha256Hex(segment.trend))
		throw new Error("recorded soak trend differs from replay");
}

// Keep failed diagnostics and hash the final verdict. A fresh run cannot
// claim success with child or timing evidence that replay would reject.
export function finalizeSoakSegment(
	segment: SegmentMetadata,
): string | undefined {
	let failure: string | undefined;
	if (segment.status === "pass") {
		try {
			validateSegmentElapsed(segment);
			verifyPhaseEvidence(segment);
		} catch (error) {
			segment.status = "fail";
			failure = String(error);
		}
	}
	segment.segmentHash = sha256Hex({ ...segment, segmentHash: undefined });
	return failure;
}
function validateSegment(segment: SegmentMetadata): void {
	const gap = segment.thresholds?.maxGapMs;
	if (!Number.isSafeInteger(gap) || gap < 0 || gap > GAP_LIMIT_MS)
		throw new Error("invalid recorded soak gap limit");
	if (segment.mode !== "segment") {
		throw new Error(`artifact ${segment.actualCommit} is not a segment record`);
	}
	if (segment.status !== "pass") {
		throw new Error(`segment ${segment.segmentIndex} did not pass`);
	}
	if (
		segment.durationSeconds > SEGMENT_MAX_SECONDS &&
		segment.segmentCount > 1
	) {
		throw new Error(
			`segment ${segment.segmentIndex} duration ${segment.durationSeconds}s exceeded ${SEGMENT_MAX_SECONDS}s hosted cap`,
		);
	}
	for (const [name, compiler] of [
		["CC", segment.toolchain.cc],
		["CXX", segment.toolchain.cxx],
	] as const) {
		if (!compiler?.path || !compiler.version) {
			throw new Error(
				`segment ${segment.segmentIndex} is missing ${name} compiler identity`,
			);
		}
	}
	// Segments recorded on a WritableStream-leaking runtime are not evidence,
	// no matter what verdict they carry; refuse them at aggregation too, not
	// just at generation.
	if (bunVersionAtLeast(segment.toolchain.bun, "1.6.0"))
		throw new Error("soak evidence requires Bun >= 1.5.0 and < 1.6.0");
	if (!bunVersionAtLeast(segment.toolchain.bun, MIN_BUN_VERSION)) {
		throw new Error(
			`segment ${segment.segmentIndex} was recorded on Bun ${segment.toolchain.bun}; ` +
				`soak evidence requires Bun >= ${MIN_BUN_VERSION} and < 1.6.0 (WritableStream leak on rejected close)`,
		);
	}
	const expectedHash = sha256Hex({
		...segment,
		segmentHash: undefined,
	});
	if (segment.segmentHash !== expectedHash) {
		throw new Error(`segment ${segment.segmentIndex} hash mismatch`);
	}
	if (!segment.source || typeof segment.source.head !== "string") {
		throw new Error(`segment ${segment.segmentIndex} is missing its source`);
	}
	if (typeof segment.source.dirty !== "boolean") {
		throw new Error(
			`segment ${segment.segmentIndex} did not record tree cleanliness`,
		);
	}
	if (!segment.workflowSource) {
		throw new Error(
			`segment ${segment.segmentIndex} is missing its workflow source`,
		);
	}
	validateDeliveryRecord(segment);
	validateSegmentElapsed(segment);
	const classes = segment.requiredOperationClasses;
	if (!Array.isArray(classes))
		throw new Error("missing required operation classes");
	for (const name of REQUIRED_SEGMENT_OPERATION_CLASSES) {
		if (!classes.includes(name)) {
			throw new Error(
				`segment ${segment.segmentIndex} did not require the ${name} operation class`,
			);
		}
		const count = segment.observedOperationCounts?.[name];
		if (!Number.isSafeInteger(count) || count <= 0) {
			throw new Error(
				`segment ${segment.segmentIndex} missing required operation class ${name}`,
			);
		}
	}
	if (classes.length !== REQUIRED_SEGMENT_OPERATION_CLASSES.length) {
		throw new Error(
			`segment ${segment.segmentIndex} declared duplicate or unknown operation classes`,
		);
	}
	for (const phase of ["baselineMetrics", "finalMetrics"] as const) {
		for (const key of [
			"fd",
			"sockets",
			"sessionsActive",
			"streamsActive",
			"sessionTasksActive",
			"streamTasksActive",
			"queuedBytesGlobal",
			"rssMb",
			"heapUsedMb",
		] as const) {
			const value = segment[phase]?.[key];
			const numeric =
				key === "rssMb" || key === "heapUsedMb"
					? Number.isFinite(value)
					: Number.isSafeInteger(value);
			if (!numeric || value < 0) {
				throw new Error(
					`segment ${segment.segmentIndex} invalid ${phase}.${key}`,
				);
			}
		}
	}
	for (const sample of segment.samples) {
		for (const key of [
			"fd",
			"sockets",
			"sessions",
			"streams",
			"sessionTasks",
			"streamTasks",
			"queued",
			"objectCount",
		] as const) {
			const value = sample[key];
			if (key === "objectCount" && value === undefined) continue;
			if (value === undefined || !Number.isSafeInteger(value) || value < 0)
				throw new Error(
					`segment ${segment.segmentIndex} invalid sample.${key}`,
				);
		}
		for (const key of [
			"rss",
			"heapUsedMb",
			"rawRssMb",
			"rssAnonMb",
			"vmSwapMb",
			"committedMb",
			"heapCapacityMb",
			"privateDirtyMb",
			"lazyFreeMb",
			"anonymousMb",
		] as const) {
			const value = sample[key];
			if (key !== "rss" && key !== "heapUsedMb" && value === undefined)
				continue;
			if (value === undefined || !Number.isFinite(value) || value < 0)
				throw new Error(
					`segment ${segment.segmentIndex} invalid sample.${key}`,
				);
		}
	}
	if (
		segment.finalMetrics.sessionTasksActive >
			segment.baselineMetrics.sessionTasksActive + TASK_RECOVERY_TOLERANCE ||
		segment.finalMetrics.streamTasksActive >
			segment.baselineMetrics.streamTasksActive + TASK_RECOVERY_TOLERANCE ||
		segment.finalMetrics.queuedBytesGlobal >
			segment.baselineMetrics.queuedBytesGlobal +
				QUEUE_RECOVERY_TOLERANCE_BYTES ||
		segment.finalMetrics.fd >
			segment.baselineMetrics.fd + FD_RECOVERY_TOLERANCE ||
		segment.finalMetrics.sockets >
			segment.baselineMetrics.sockets + SOCKET_RECOVERY_TOLERANCE ||
		segment.finalMetrics.sessionsActive >
			segment.baselineMetrics.sessionsActive ||
		segment.finalMetrics.streamsActive > segment.baselineMetrics.streamsActive
	) {
		throw new Error(
			`segment ${segment.segmentIndex} cleanup did not recover to baseline`,
		);
	}
	const initial = sha256Hex({
		baselineMetrics: summarizeRuntimeForHash(segment.baselineMetrics),
	});
	if (segment.initialStateHash !== initial)
		throw new Error(
			`segment ${segment.segmentIndex} initial state hash mismatch`,
		);
	const final = sha256Hex({
		finalMetrics: summarizeRuntimeForHash(segment.finalMetrics),
		mainLoad: segment.mainLoad,
		phases: segment.phaseRecords,
		trend: segment.trend,
	});
	if (segment.finalStateHash !== final)
		throw new Error(
			`segment ${segment.segmentIndex} final state hash mismatch`,
		);
	verifyPhaseEvidence(segment);
}

// Release summaries allow one printable version line. The raw segments
// retain both complete banners and toolchain drift checks compare them in full.
function publishedCompiler({ path, version }: ToolIdentity) {
	return {
		path,
		version: version.split(/[\r\n]/, 1)[0] ?? "",
		versionSha256: createHash("sha256").update(version).digest("hex"),
	};
}

export function aggregateSegments(
	segmentArtifacts: SegmentMetadata[],
): AggregateSummary {
	if (segmentArtifacts.length === 0) {
		throw new Error("no segment artifacts supplied");
	}
	const ordered = [...segmentArtifacts].sort(
		(left, right) => left.segmentIndex - right.segmentIndex,
	);
	for (const segment of ordered) validateSegment(segment);

	const first = ordered[0];
	if (!first) throw new Error("no segment artifacts supplied");
	const expectedCount = first.segmentCount;
	if (ordered.length !== expectedCount) {
		throw new Error(
			`expected ${expectedCount} segments, found ${ordered.length}`,
		);
	}

	for (const [index, current] of ordered.entries()) {
		if (current.segmentIndex !== index + 1) {
			throw new Error(`missing or duplicate segment index around ${index + 1}`);
		}
		if (current.segmentCount !== expectedCount) {
			throw new Error(`segment ${current.segmentIndex} count drifted`);
		}
		if (current.actualCommit !== current.candidateCommit) {
			throw new Error(
				`segment ${current.segmentIndex} actual commit does not match candidate commit`,
			);
		}
		if (
			current.actualCommit !== first.actualCommit ||
			current.candidateCommit !== first.candidateCommit
		) {
			throw new Error(`segment ${current.segmentIndex} commit drifted`);
		}
		if (current.seed !== first.seed) {
			throw new Error(`segment ${current.segmentIndex} seed drifted`);
		}
		if (current.continuityTokenDigest !== first.continuityTokenDigest) {
			throw new Error(
				`segment ${current.segmentIndex} continuity token drifted`,
			);
		}
		if (sha256Hex(current.toolchain) !== sha256Hex(first.toolchain)) {
			throw new Error(`segment ${current.segmentIndex} toolchain drifted`);
		}
		for (const [field, left, right] of [
			["durationSeconds", current.durationSeconds, first.durationSeconds],
			["source", current.source, first.source],
			["workflowSource", current.workflowSource, first.workflowSource],
			["runnerType", current.runnerType, first.runnerType],
			["runnerMode", current.runnerMode, first.runnerMode],
			["runnerProfile", current.runnerProfile, first.runnerProfile],
			["rates", current.rates, first.rates],
			["thresholds", current.thresholds, first.thresholds],
			["debugKnobs", current.debugKnobs ?? null, first.debugKnobs ?? null],
			[
				"delivery configuration",
				h7DeliveryConfig(current.h7Delivery),
				h7DeliveryConfig(first.h7Delivery),
			],
		] as const) {
			if (sha256Hex(left) !== sha256Hex(right)) {
				throw new Error(
					`segment ${current.segmentIndex} ${field} drifted from segment 1`,
				);
			}
		}
		if (index === 0) {
			if (current.previousFinalHash !== null) {
				throw new Error("segment 1 cannot have a predecessor");
			}
			continue;
		}
		const previous = ordered[index - 1];
		if (!previous) {
			throw new Error(`segment ${current.segmentIndex} has no predecessor`);
		}
		if (current.previousFinalHash !== previous.finalStateHash) {
			throw new Error(
				`segment ${current.segmentIndex} previousFinalHash does not chain from segment ${previous.segmentIndex}`,
			);
		}
		const elapsed = current.startedAtMs - previous.endedAtMs;
		if (elapsed < -OVERLAP_SKEW_MS) {
			throw new Error(
				`segment ${current.segmentIndex} overlaps segment ${previous.segmentIndex}`,
			);
		}
		// Ambient settings can tighten but never relax the recorded campaign.
		const allowed = Math.min(current.thresholds.maxGapMs, MAX_AGGREGATE_GAP_MS);
		if (elapsed > allowed) {
			throw new Error(
				`segment ${current.segmentIndex} gap ${elapsed}ms exceeded ${allowed}ms`,
			);
		}
	}

	const datagramsSent = ordered.reduce(
		(sum, segment) => sum + segment.h7Delivery.datagramsSent,
		0,
	);
	const datagramsReceived = ordered.reduce(
		(sum, segment) => sum + segment.h7Delivery.datagramsReceived,
		0,
	);

	if (
		!Number.isSafeInteger(datagramsSent) ||
		!Number.isSafeInteger(datagramsReceived)
	) {
		throw new Error("unsafe aggregate datagram totals");
	}

	const aggregatePayload = {
		mode: "aggregate" as const,
		status: "pass" as const,
		segmentCount: ordered.length,
		expectedSegmentCount: expectedCount,
		candidateCommit: first.candidateCommit,
		seed: first.seed,
		continuityTokenDigest: first.continuityTokenDigest,
		source: first.source,
		workflowSource: first.workflowSource,
		runnerType: first.runnerType,
		runnerMode: first.runnerMode,
		runnerProfile: first.runnerProfile,
		rates: first.rates,
		thresholds: first.thresholds,
		debugKnobs: first.debugKnobs ?? null,
		h7Delivery: h7DeliveryConfig(first.h7Delivery),
		datagramsSent,
		datagramsReceived,
		deliveryRatio: datagramsSent > 0 ? datagramsReceived / datagramsSent : 0,
		// Keep the full original toolchain for internal reports and historical H7 replay.
		toolchain:
			first.durationSeconds * expectedCount >= 86400
				? {
						...first.toolchain,
						cc: publishedCompiler(first.toolchain.cc),
						cxx: publishedCompiler(first.toolchain.cxx),
					}
				: first.toolchain,
		segments: ordered.map((segment) => ({
			index: segment.segmentIndex,
			file: `soak-segment-${String(segment.segmentIndex).padStart(2, "0")}-of-${String(expectedCount).padStart(2, "0")}.json`,
			finalStateHash: segment.finalStateHash,
			startedAtMs: segment.startedAtMs,
			endedAtMs: segment.endedAtMs,
			status: segment.status,
		})),
		totalDurationSeconds: ordered.reduce(
			(sum, segment) => sum + segment.durationSeconds,
			0,
		),
	};

	return {
		...aggregatePayload,
		aggregateHash: sha256Hex(aggregatePayload),
	};
}

export function computeSegmentObservedOperationCounts(
	mainLoad: Pick<LoadClientSummary, "observedOperationCounts">,
	phases: Pick<PhaseRecord, "name" | "pass" | "load" | "rotationFingerprint">[],
): OperationCounts<SegmentOperationClass> {
	return normalizeSegmentOperationCounts({
		"datagram-echo": mainLoad.observedOperationCounts["datagram-echo"],
		"uni-echo": mainLoad.observedOperationCounts["uni-echo"],
		"bidi-echo": mainLoad.observedOperationCounts["bidi-echo"],
		"stream-reset": mainLoad.observedOperationCounts["stream-reset"],
		"stop-sending": mainLoad.observedOperationCounts["stop-sending"],
		"idle-peers": phases.some(
			(phase) => phase.name === "idle-peers" && phase.pass,
		)
			? 1
			: 0,
		overload: phases.some((phase) => phase.name === "overload" && phase.pass)
			? 1
			: 0,
		"reconnect-churn": phases.reduce(
			(count, phase) =>
				phase.name === "reconnect-churn"
					? count + Math.max(0, phase.load?.observedReconnects ?? 0)
					: count,
			0,
		),
		"cert-rotation": phases.some(
			(phase) =>
				phase.name === "cert-rotation" &&
				phase.pass &&
				typeof phase.rotationFingerprint === "string",
		)
			? 1
			: 0,
	});
}

export async function readProcessTextBounded(
	label: string,
	proc: Bun.Subprocess,
	timeoutMs: number = LOAD_IO_TIMEOUT_MS,
	allowNoMatches = false,
): Promise<string> {
	const exitGraceMs = Math.min(CHILD_EXIT_GRACE_MS, Math.max(25, timeoutMs));
	const out = captureOutput(
		proc.stdout instanceof ReadableStream ? proc.stdout : undefined,
	);
	const err = captureOutput(
		proc.stderr instanceof ReadableStream ? proc.stderr : undefined,
	);
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		const [stdout, stderr, status] = await Promise.race([
			Promise.all([out.promise, err.promise, proc.exited]),
			new Promise<never>((_, reject) => {
				timer = setTimeout(
					() => reject(new Error(`${label} timed out after ${timeoutMs}ms`)),
					timeoutMs,
				);
			}),
		]);
		if (allowNoMatches && status === 1 && !stdout && !stderr) return "";
		if (
			status !== 0 ||
			stderr ||
			/(^|\n)\[output (read failed|truncated)/.test(stdout)
		) {
			throw new Error(
				`${label} failed (exit ${status}): ${stderr || stdout.slice(0, 256)}`,
			);
		}
		return stdout;
	} catch (error) {
		if (proc.exitCode === null) {
			signalChild(proc, "SIGTERM");
			if ((await waitForChildExit(proc, exitGraceMs)) === undefined) {
				signalChild(proc, "SIGKILL");
				await waitForChildExit(proc, exitGraceMs);
			}
		}
		throw error;
	} finally {
		clearTimeout(timer);
		await Promise.race([
			Promise.all([out.cancel(), err.cancel()]),
			new Promise<void>((resolve) => {
				timer = setTimeout(resolve, CHILD_OUTPUT_DRAIN_MS);
			}),
		]);
		clearTimeout(timer);
	}
}

/** lsof exits 1 with empty output when a socket filter matches nothing. */
export async function countLsof(
	proc: Bun.Subprocess,
	sockets: boolean,
	timeoutMs = LOAD_IO_TIMEOUT_MS,
): Promise<number> {
	const output = await readProcessTextBounded(
		sockets ? "socket-count:lsof" : "fd-count:lsof",
		proc,
		timeoutMs,
		sockets,
	);
	if (sockets && !output) {
		if (proc.exitCode === 1) return 0;
		throw new Error("socket-count:lsof missing output");
	}
	// Do not trim away a truncated final record or a blank body row. Both
	// callers select one PID. NAME and other trailing columns vary by device.
	if (!output.endsWith("\n")) throw new Error("invalid lsof output");
	const [header, ...rows] = output.slice(0, -1).split("\n");
	if (!/^COMMAND\s+PID\s+USER\s+FD(?:\s|$)/.test(header ?? "") || !rows.length)
		throw new Error("invalid lsof output");
	let selectedPid: string | undefined;
	for (const row of rows) {
		const fields = row.trim().split(/\s+/, 4);
		const pid = fields[1] ?? "";
		const descriptor = fields[3] ?? "";
		// lsof(8) FD includes special files as well as a number optionally
		// followed by access mode and lock characters.
		if (
			!/^[1-9]\d*$/.test(pid) ||
			!Number.isSafeInteger(Number(pid)) ||
			(selectedPid !== undefined && selectedPid !== pid) ||
			!/^(?:cwd|txt|rtd|mem|mmap|ltx|pd|jld|tr|m86|v86|L\d+|M[\da-fA-F]{2}|\d+)(?:[rwu]|[rwu-][NrRwWuUxX])?$/.test(
				descriptor,
			)
		)
			throw new Error("invalid lsof output");
		selectedPid = pid;
	}
	return rows.length;
}

async function getFdCount(pid: number): Promise<number> {
	if (process.platform === "linux")
		return readdirSync(`/proc/${pid}/fd`).length;
	return countLsof(
		Bun.spawn(["lsof", "-nP", "-p", String(pid)], {
			stdout: "pipe",
			stderr: "pipe",
		}),
		false,
	);
}

/**
 * The memory the OS actually charges the process — phys_footprint on macOS,
 * smaps Rss-LazyFree on Linux, raw RSS as a last resort. Raw RSS retains
 * MADV_FREE'd allocator arenas and clean file-backed pages, so trend/recovery
 * rules on it fail on healthy processes (the exact false signal the
 * charged-metric comparator in distributed-scale was built to fix).
 */
function getChargedMb(): number {
	return readPhysFootprintMb() ?? getRssMb();
}

const MEMORY_METRIC =
	readPhysFootprintMb() != null
		? process.platform === "linux"
			? "smaps-lazyfree"
			: "phys-footprint"
		: "rss-fallback";

function getRssMb(): number {
	try {
		return (process.memoryUsage?.()?.rss ?? 0) / (1024 * 1024);
	} catch (err) {
		console.warn("soak-addon: failed to read process RSS:", err);
		return 0;
	}
}

function getHeapUsedMb(): number {
	try {
		return (process.memoryUsage?.()?.heapUsed ?? 0) / (1024 * 1024);
	} catch (err) {
		console.warn("soak-addon: failed to read process heap usage:", err);
		return 0;
	}
}

/** RssAnon + VmSwap from /proc/self/status (null off Linux). Swap-blind RSS
 * reported ~flat while the 2026-08-08 soak committed 3.5GB. */
function readProcStatusMemMb(): {
	rssAnonMb: number;
	vmSwapMb: number;
} | null {
	if (process.platform !== "linux") return null;
	try {
		const status = readFileSync("/proc/self/status", "utf8");
		const grab = (key: string): number | null => {
			const match = status.match(new RegExp(`^${key}:\\s+(\\d+) kB`, "m"));
			return match ? Number(match[1]) / 1024 : null;
		};
		const rssAnonMb = grab("RssAnon");
		const vmSwapMb = grab("VmSwap");
		if (rssAnonMb == null || vmSwapMb == null) return null;
		return { rssAnonMb, vmSwapMb };
	} catch {
		return null;
	}
}

/** Private_Dirty / LazyFree / Anonymous from /proc/self/smaps_rollup (null
 * off Linux). Splits committed drift into live data (Private_Dirty growing)
 * vs allocator arena slack (LazyFree growing) — the discriminator the
 * committed metric alone cannot provide. */
function readSmapsRollupMb(): {
	privateDirtyMb: number;
	lazyFreeMb: number;
	anonymousMb: number;
} | null {
	if (process.platform !== "linux") return null;
	try {
		const rollup = readFileSync("/proc/self/smaps_rollup", "utf8");
		const grab = (key: string): number | null => {
			const match = rollup.match(new RegExp(`^${key}:\\s+(\\d+) kB`, "m"));
			return match ? Number(match[1]) / 1024 : null;
		};
		const privateDirtyMb = grab("Private_Dirty");
		if (privateDirtyMb == null) return null;
		return {
			privateDirtyMb,
			lazyFreeMb: grab("LazyFree") ?? 0,
			anonymousMb: grab("Anonymous") ?? 0,
		};
	} catch {
		return null;
	}
}

const HEAP_DEBUG = process.env.SOAK_HEAP_DEBUG === "1";
const HEAP_DEBUG_INTERVAL_MS = requireNumberEnv(
	"SOAK_HEAP_DEBUG_INTERVAL_MS",
	10 * 60 * 1000,
);
/** Circuit breaker: abort with a partial artifact flushed once committed
 * memory (RssAnon+VmSwap) crosses this, instead of riding swap into an
 * untrappable kernel SIGKILL. 0 = disabled. */
const COMMITTED_ABORT_MB = requireNumberEnv("SOAK_COMMITTED_ABORT_MB", 0);

type JscHeapStats = {
	heapSize: number;
	heapCapacity: number;
	objectCount: number;
	objectTypeCounts: Record<string, number>;
};

let jscHeapStats: (() => JscHeapStats) | null | undefined;

function getJscHeapStats(): JscHeapStats | null {
	if (jscHeapStats === undefined) {
		try {
			jscHeapStats = require("bun:jsc").heapStats as () => JscHeapStats;
		} catch {
			jscHeapStats = null;
		}
	}
	if (!jscHeapStats) return null;
	try {
		return jscHeapStats();
	} catch {
		return null;
	}
}

export function countProcSockets(
	procFdDir: string,
	readLink: (path: string) => string = readlinkSync,
): number {
	return readdirSync(procFdDir).reduce((count, entry) => {
		try {
			return readLink(join(procFdDir, entry)).startsWith("socket:")
				? count + 1
				: count;
		} catch (error) {
			// A descriptor can disappear between the directory scan and readlink.
			if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return count;
			throw error;
		}
	}, 0);
}

async function getSocketCount(pid: number): Promise<number> {
	if (process.platform === "linux") return countProcSockets(`/proc/${pid}/fd`);
	return countLsof(
		Bun.spawn(["lsof", "-nP", "-a", "-p", String(pid), "-iTCP", "-iUDP"], {
			stdout: "pipe",
			stderr: "pipe",
		}),
		true,
	);
}

function sleep(ms: number): Promise<void> {
	return Bun.sleep(ms);
}

async function readWithTimeout<T>(
	reader: { read(): Promise<ReaderResult<T>> },
	timeoutMs: number,
	label: string,
): Promise<ReaderResult<T>> {
	return await Promise.race([
		reader.read(),
		sleep(timeoutMs).then(() => {
			throw new Error(`${label} timed out after ${timeoutMs}ms`);
		}),
	]);
}

/**
 * Accept-loop read for long-running soak service: an idle window is normal
 * traffic shape, not a failure, so the timeout re-arms instead of killing the
 * loop (a killed loop silently stops serving that session's streams for the
 * rest of the soak — the exact defect behind the perpetual per-push soak red).
 * One read promise persists across timeouts: racing a FRESH read each retry
 * would leave the previous read pending, and it would swallow the next
 * arriving stream with no consumer. Exits via {done} when the session closes.
 * An occasional heartbeat warn keeps hang-detection signal without log spam.
 */
async function readWithIdleRetry<T>(
	reader: { read(): Promise<ReaderResult<T>> },
	timeoutMs: number,
	label: string,
): Promise<ReaderResult<T>> {
	const pending = reader.read();
	let idleWindows = 0;
	while (true) {
		try {
			return await Promise.race([
				pending,
				sleep(timeoutMs).then(() => {
					throw new Error(`${label} idle for ${timeoutMs}ms`);
				}),
			]);
		} catch (error) {
			if (
				error instanceof Error &&
				error.message.endsWith(`idle for ${timeoutMs}ms`)
			) {
				idleWindows += 1;
				if (idleWindows % 12 === 0) {
					console.warn(
						`soak-addon: ${label} idle for ${idleWindows} windows of ${timeoutMs}ms; still serving`,
					);
				}
				continue;
			}
			throw error;
		}
	}
}

function requireReadValue<T>(value: T | undefined, label: string): T {
	if (value === undefined) {
		throw new Error(`${label} ended without a value`);
	}
	return value;
}

async function collectReadable(
	stream: ReadableStream<Uint8Array>,
	label: string,
): Promise<Buffer> {
	const reader = stream.getReader();
	const chunks: Buffer[] = [];
	try {
		while (true) {
			const next = await readWithTimeout(reader, LOAD_IO_TIMEOUT_MS, label);
			if (next.done) break;
			const chunk = requireReadValue(next.value, label);
			chunks.push(Buffer.from(chunk));
		}
		return Buffer.concat(chunks);
	} finally {
		try {
			reader.releaseLock();
		} catch {
			// Teardown can race lock release.
		}
	}
}

async function writeWebWritable(
	stream: WritableStream<Uint8Array>,
	value: Uint8Array,
): Promise<void> {
	const writer = stream.getWriter();
	try {
		await writer.write(value);
		await writer.close();
	} finally {
		writer.releaseLock();
	}
}

function continuityDigest(token: string): string {
	return createHash("sha256").update(token).digest("hex");
}

function phasePlan(durationSeconds: number): {
	name: string;
	startOffsetMs: number;
	durationMs: number;
}[] {
	const totalMs = durationSeconds * 1000;
	const rawSlotMs = process.env.SOAK_PHASE_SLOT_MS;
	const minSlotMs = rawSlotMs
		? Math.max(5_000, Number.parseInt(rawSlotMs, 10) || 45_000)
		: 45_000;
	const slot = Math.max(minSlotMs, Math.floor(totalMs / 12));
	return [
		{ name: "steady-state", startOffsetMs: slot, durationMs: slot },
		{ name: "overload", startOffsetMs: slot * 3, durationMs: slot },
		{ name: "idle-peers", startOffsetMs: slot * 5, durationMs: slot },
		{ name: "reconnect-churn", startOffsetMs: slot * 7, durationMs: slot },
		{ name: "cert-rotation", startOffsetMs: slot * 9, durationMs: slot },
	];
}

type CapturedOutput = {
	promise: Promise<string>;
	cancel: () => Promise<void>;
};

function captureOutput(
	stream: ReadableStream<Uint8Array> | null | undefined,
): CapturedOutput {
	if (!stream) return { promise: Promise.resolve(""), cancel: async () => {} };
	const reader = stream.getReader();
	let settled = false;
	const promise = (async () => {
		const chunks: Uint8Array[] = [];
		let retainedBytes = 0;
		let truncated = false;
		try {
			while (true) {
				const { done, value } = await reader.read();
				if (done) break;
				const remaining = Math.max(CHILD_OUTPUT_LIMIT_BYTES - retainedBytes, 0);
				if (retainedBytes < CHILD_OUTPUT_LIMIT_BYTES) {
					const retained =
						value.byteLength > remaining ? value.slice(0, remaining) : value;
					chunks.push(retained);
					retainedBytes += retained.byteLength;
				}
				if (value.byteLength > remaining) {
					truncated = true;
				}
			}
		} catch (error) {
			return `[output read failed: ${error instanceof Error ? error.message : String(error)}]`;
		} finally {
			settled = true;
			reader.releaseLock();
		}
		const bytes = new Uint8Array(retainedBytes);
		let offset = 0;
		for (const chunk of chunks) {
			bytes.set(chunk, offset);
			offset += chunk.byteLength;
		}
		const suffix = truncated
			? `\n[output truncated at ${CHILD_OUTPUT_LIMIT_BYTES} bytes]`
			: "";
		return `${new TextDecoder().decode(bytes)}${suffix}`;
	})();
	return {
		promise,
		cancel: async () => {
			if (settled) return;
			try {
				await reader.cancel("bounded output drain deadline reached");
			} catch {
				// The child may close the pipe between the deadline and cancellation.
			}
		},
	};
}

async function waitForChildExit(
	child: Bun.Subprocess,
	timeoutMs: number,
): Promise<number | undefined> {
	const result = await Promise.race([
		child.exited.then((code) => ({ exited: true as const, code })),
		Bun.sleep(timeoutMs).then(() => ({ exited: false as const })),
	]);
	return result.exited ? result.code : undefined;
}

function signalChild(
	child: Bun.Subprocess,
	signal: "SIGTERM" | "SIGKILL",
): void {
	try {
		child.kill(signal);
	} catch {
		// Exit can race the bounded signal escalation.
	}
}

export async function runLoadClient(
	name: string,
	args: string[],
	timeoutMs: number,
): Promise<LoadClientSummary> {
	const startedAtMs = Date.now();
	const child = Bun.spawn(args, {
		cwd: ROOT,
		stdout: "pipe",
		stderr: "pipe",
		env: { ...process.env, RUST_BACKTRACE: "1", LOAD_SOAK_ACCOUNTING: "1" },
	});
	const stdoutCapture = captureOutput(child.stdout);
	const stderrCapture = captureOutput(child.stderr);
	let exitCode = await waitForChildExit(child, timeoutMs);
	const timedOut = exitCode === undefined;
	if (timedOut) {
		signalChild(child, "SIGTERM");
		exitCode = await waitForChildExit(child, CHILD_EXIT_GRACE_MS);
		if (exitCode === undefined) {
			signalChild(child, "SIGKILL");
			exitCode = await waitForChildExit(child, CHILD_EXIT_GRACE_MS);
		}
	}

	let output = await Promise.race([
		Promise.all([stdoutCapture.promise, stderrCapture.promise]).then(
			([stdout, stderr]) => ({ drained: true as const, stdout, stderr }),
		),
		Bun.sleep(CHILD_OUTPUT_DRAIN_MS).then(() => ({ drained: false as const })),
	]);
	if (!output.drained) {
		// A stream source can leave cancel() pending even after its reader
		// observes EOF. Bound cancellation and final output by the same deadline.
		output = await Promise.race([
			Promise.all([
				stdoutCapture.promise,
				stderrCapture.promise,
				stdoutCapture.cancel(),
				stderrCapture.cancel(),
			]).then(([stdout, stderr]) => ({
				drained: true as const,
				stdout,
				stderr,
			})),
			Bun.sleep(CHILD_OUTPUT_DRAIN_MS).then(() => ({
				drained: false as const,
			})),
		]);
	}
	const stdout = output.drained
		? output.stdout
		: "[stdout drain deadline exceeded]";
	const stderr = output.drained
		? output.stderr
		: "[stderr drain deadline exceeded]";
	const endedAtMs = Date.now();
	if (stdout.trim()) console.log(`${name}: stdout\n${stdout.trim()}`);
	if (stderr.trim()) console.warn(`${name}: stderr\n${stderr.trim()}`);
	return summarizeLoadClient(
		name,
		startedAtMs,
		endedAtMs,
		exitCode ?? -1,
		timedOut,
		stdout,
		stderr,
	);
}

async function buildLoadClient(): Promise<void> {
	console.log("soak-addon: building load-client (release)...");
	await $`cd ${ROOT} && CARGO_TARGET_DIR=${ROOT}/target cargo build -p reference --bin load-client --release`.quiet();
}

function createTlsMaterial(): GeneratedCert | null {
	try {
		return generateLocalhostCert();
	} catch {
		return null;
	}
}

async function rotateCertificate(server: WebTransportServer): Promise<string> {
	const rotated = createTlsMaterial();
	if (!rotated)
		throw new Error(
			"certificate rotation unavailable: localhost cert generation failed",
		);
	try {
		await server.updateCert({
			certPem: rotated.certPem,
			keyPem: rotated.keyPem,
		});
		return sha256Hex(rotated.certPem);
	} finally {
		rotated.cleanup();
	}
}

async function snapshotRuntime(
	server: WebTransportServer,
	pid: number,
	peakSessions = 0,
	peakStreams = 0,
): Promise<RuntimeSnapshot & { peakSessions: number; peakStreams: number }> {
	const metrics = server.metricsSnapshot();
	return {
		rssMb: getRssMb(),
		chargedMb: getChargedMb(),
		heapUsedMb: getHeapUsedMb(),
		fd: await getFdCount(pid),
		sockets: await getSocketCount(pid),
		sessionsActive: metrics.sessionsActive,
		streamsActive: metrics.streamsActive,
		sessionTasksActive: metrics.sessionTasksActive,
		streamTasksActive: metrics.streamTasksActive,
		queuedBytesGlobal: metrics.queuedBytesGlobal,
		peakSessions,
		peakStreams,
	};
}

function summarizeRuntimeForHash(
	snapshot: RuntimeSnapshot & { peakSessions?: number; peakStreams?: number },
): Record<string, number> {
	return {
		rssMb: snapshot.rssMb,
		chargedMb: snapshot.chargedMb,
		heapUsedMb: snapshot.heapUsedMb,
		fd: snapshot.fd,
		sockets: snapshot.sockets,
		sessionsActive: snapshot.sessionsActive,
		streamsActive: snapshot.streamsActive,
		sessionTasksActive: snapshot.sessionTasksActive,
		streamTasksActive: snapshot.streamTasksActive,
		queuedBytesGlobal: snapshot.queuedBytesGlobal,
		peakSessions: snapshot.peakSessions ?? 0,
		peakStreams: snapshot.peakStreams ?? 0,
	};
}

async function runSegment(): Promise<void> {
	checkSoakMemoryPolicy(
		{
			rssCeilMb: RSS_CEIL_MB,
			rssTrendMaxRel: RSS_TREND_MAX_REL,
			rssTrendMinAbsMb: RSS_TREND_MIN_ABS_MB,
		},
		SESSIONS,
	);
	assertBunVersion();
	const expectedClient = process.env.SOAK_CLIENT_SHA256;
	if (expectedClient === undefined) await buildLoadClient();
	else if (
		!/^[a-f0-9]{64}$/.test(expectedClient) ||
		createHash("sha256").update(readFileSync(CLIENT_BIN)).digest("hex") !==
			expectedClient
	)
		throw new Error("soak client checksum mismatch");

	const candidateCommit = process.env.SOAK_CANDIDATE_COMMIT ?? gitCommit();
	const actualCommit = gitCommit();
	if (candidateCommit !== actualCommit) {
		throw new Error(
			`candidate commit ${candidateCommit} does not match working HEAD ${actualCommit}`,
		);
	}

	const segmentIndex = parseInt(process.env.SOAK_SEGMENT_INDEX ?? "1", 10);
	const segmentCount = parseInt(process.env.SOAK_SEGMENT_COUNT ?? "1", 10);
	if (segmentCount > 1 && DURATION > SEGMENT_MAX_SECONDS) {
		throw new Error(
			`segment duration ${DURATION}s exceeds hosted cap ${SEGMENT_MAX_SECONDS}s`,
		);
	}
	const seed = process.env.SOAK_SEED ?? randomUUID();
	const rawContinuityToken =
		process.env.SOAK_CONTINUITY_TOKEN ?? `${candidateCommit}:${seed}`;
	const previousFinalHash = process.env.SOAK_PREVIOUS_FINAL_HASH || null;
	const artifactsOut =
		process.env.SOAK_ARTIFACTS_OUT ??
		join(
			ROOT,
			`tools/load/soak-artifacts-seg-${String(segmentIndex).padStart(2, "0")}.json`,
		);
	ensureDirectory(resolve(artifactsOut, ".."));

	const initialTls = createTlsMaterial();
	const server = createServer({
		port: 0,
		tls: initialTls
			? { certPem: initialTls.certPem, keyPem: initialTls.keyPem }
			: { certPem: "", keyPem: "" },
		limits: {
			maxSessions: Math.min(SESSIONS + 500, 5000),
			maxHandshakesInFlight: Math.min(SESSIONS + 200, 5000),
		},
		rateLimits: {
			handshakesPerSec: Math.max(SESSIONS * 2, 400),
			handshakesBurst: Math.max(SESSIONS * 4, 1000),
			handshakesBurstPerPrefix: Math.max(SESSIONS * 4, 1000),
			streamsPerSec: Math.max(SESSIONS * 4, 1000),
			streamsBurst: Math.max(SESSIONS * 8, 2000),
			datagramsPerSec: Math.max(SESSIONS * 20, 10000),
			datagramsBurst: Math.max(SESSIONS * 40, 20000),
		},
		onSession: async (session) => {
			void (async () => {
				try {
					for await (const datagram of session.incomingDatagrams()) {
						const text = Buffer.from(datagram).toString("utf8");
						if (text.startsWith(PROBE_DATAGRAM_PREFIX)) {
							await session.sendDatagram(datagram);
						}
					}
				} catch (error) {
					console.warn("soak-addon: datagram loop failed:", error);
				}
			})();
			void (async () => {
				const reader = session.incomingBidirectionalStreams.getReader();
				try {
					while (true) {
						const next = await readWithIdleRetry(
							reader,
							LOAD_IO_TIMEOUT_MS,
							"incoming bidi stream",
						);
						if (next.done) return;
						const duplex = next.value;
						void (async (duplex: WebIncomingBidi) => {
							try {
								const body = await collectReadable(
									duplex.readable,
									"bidi payload",
								);
								const text = body.toString("utf8");
								if (text.startsWith(PROBE_BIDI_RESET_PREFIX)) {
									duplex[WT_RESET]?.(42);
									return;
								}
								if (text.startsWith(PROBE_BIDI_ECHO_PREFIX)) {
									await writeWebWritable(duplex.writable, body);
									return;
								}
								if (text.startsWith(LOAD_BIDI_PREFIX)) {
									const writer = duplex.writable.getWriter();
									try {
										await writer.close();
									} catch (error) {
										// Load bidi clients drop their receive half by
										// design, so this close races the resulting
										// STOP_SENDING. Expected churn — warning per
										// stream produced ~1M log lines on CI and
										// stalled the job on log throughput alone.
										if (!isExpectedStreamTeardown(error)) throw error;
									} finally {
										writer.releaseLock();
									}
								}
							} catch (error) {
								if (!isExpectedStreamTeardown(error)) {
									console.warn("soak-addon: bidi handler failed:", error);
								}
							}
						})(duplex as WebIncomingBidi);
					}
				} catch (error) {
					console.warn("soak-addon: bidi loop failed:", error);
				} finally {
					try {
						reader.releaseLock();
					} catch {
						// Teardown can race lock release.
					}
				}
			})();
			void (async () => {
				const reader = session.incomingUnidirectionalStreams.getReader();
				try {
					while (true) {
						const next = await readWithIdleRetry(
							reader,
							LOAD_IO_TIMEOUT_MS,
							"incoming uni stream",
						);
						if (next.done) return;
						const incoming = requireReadValue(
							next.value,
							"incoming uni stream",
						);
						void (async (incoming: WebIncomingUni) => {
							const uniReader = incoming.getReader();
							try {
								// Decide on the FIRST chunk. A uni-stop probe's send half
								// stays open awaiting STOP_SENDING, so draining to EOF
								// before checking the prefix deadlocks into mutual
								// timeout (server waits for EOF, client for the stop) —
								// which zeroed the stop-sending operation class for the
								// whole soak.
								const first = await readWithTimeout(
									uniReader,
									LOAD_IO_TIMEOUT_MS,
									"uni payload",
								);
								if (first.done) return;
								const firstBuf = Buffer.from(
									requireReadValue(first.value, "uni payload"),
								);
								if (
									firstBuf.toString("utf8").startsWith(PROBE_UNI_STOP_PREFIX)
								) {
									uniReader.releaseLock();
									incoming[WT_STOP_SENDING]?.(0);
									return;
								}
								const restChunks: Buffer[] = [];
								while (true) {
									const next = await readWithTimeout(
										uniReader,
										LOAD_IO_TIMEOUT_MS,
										"uni payload follow-up",
									);
									if (next.done) break;
									restChunks.push(
										Buffer.from(
											requireReadValue(next.value, "uni payload follow-up"),
										),
									);
								}
								const body = Buffer.concat([firstBuf, ...restChunks]);
								const text = body.toString("utf8");
								if (text.startsWith(PROBE_UNI_ECHO_PREFIX)) {
									const writable = await session.createUnidirectionalStream();
									await new Promise<void>((resolve, reject) => {
										writable.write(body, (error) =>
											error ? reject(error) : resolve(),
										);
									});
									await new Promise<void>((resolve, reject) => {
										writable.end((error?: Error | null) =>
											error ? reject(error) : resolve(),
										);
									});
									return;
								}
								if (text.startsWith(LOAD_UNI_PREFIX)) {
									return;
								}
							} catch (error) {
								console.warn("soak-addon: uni handler failed:", error);
							} finally {
								try {
									uniReader.releaseLock();
								} catch {
									// Already released on the stop path.
								}
							}
						})(incoming);
					}
				} catch (error) {
					console.warn("soak-addon: uni loop failed:", error);
				} finally {
					try {
						reader.releaseLock();
					} catch {
						// Teardown can race lock release.
					}
				}
			})();
		},
	});

	const startedAtMs = Date.now();
	const baselineMetrics = await snapshotRuntime(server, process.pid);
	const initialStateHash = sha256Hex({
		baselineMetrics: summarizeRuntimeForHash(baselineMetrics),
	});
	const samples: Sample[] = [];
	const phases: PhaseRecord[] = [];
	const plan = phasePlan(DURATION);
	let activePhase = "baseline";
	let peakSessions = 0;
	let peakStreams = 0;
	let lastReliefAtMs = Date.now();

	// Forensics for long campaigns: every sample also streams to a JSONL
	// sidecar as it is taken, and SIGTERM/SIGINT flush a partial artifact.
	// A host that dies mid-soak (reboot, OOM cascade — systemd sends TERM
	// before KILL) otherwise leaves NOTHING: the 24h campaign that died at
	// hour 20 was undiagnosable because all state lived in this process.
	const samplesOut = artifactsOut.replace(/\.json$/, ".samples.jsonl");
	writeFileSync(samplesOut, "");
	// Reset the heap-debug sidecar alongside the samples file: a re-run in the
	// same workspace must not concatenate onto stale evidence.
	const heapTypesOut = `${samplesOut}.heap-types.jsonl`;
	writeFileSync(heapTypesOut, "");
	const flushPartial = (signal: string, exitCode: number) => {
		try {
			writeFileSync(
				artifactsOut,
				JSON.stringify(
					{
						version: 1,
						status: "aborted",
						abortSignal: signal,
						mode: "segment-partial",
						memoryMetric: MEMORY_METRIC,
						debugKnobs: {
							heapDebug: HEAP_DEBUG,
							heapDebugIntervalMs: HEAP_DEBUG_INTERVAL_MS,
							committedAbortMb: COMMITTED_ABORT_MB,
						},
						candidateCommit,
						segmentIndex,
						segmentCount,
						startedAtMs,
						abortedAtMs: Date.now(),
						elapsedSec: Math.round((Date.now() - startedAtMs) / 1000),
						plannedDurationSec: DURATION,
						activePhase,
						peakSessions,
						peakStreams,
						sampleCount: samples.length,
						samplesPath: samplesOut,
						lastSample: samples[samples.length - 1] ?? null,
						phasesCompleted: phases.map((phase) => ({
							name: phase.name,
							pass: phase.pass,
							notes: phase.notes,
						})),
					},
					null,
					2,
				),
			);
			console.error(
				`soak-addon: ${signal} at ${Math.round((Date.now() - startedAtMs) / 1000)}s — partial artifact flushed to ${artifactsOut}`,
			);
		} catch {
			// Nothing else to do on the way down.
		}
		process.exit(exitCode);
	};
	process.on("SIGTERM", () => flushPartial("SIGTERM", 143));
	process.on("SIGINT", () => flushPartial("SIGINT", 143));
	// In-loop guard failures must not become unhandled rejections that either
	// tear the process down with no artifact or sit latent while the run keeps
	// burning memory: flush the partial artifact and exit immediately.
	const abortRun = (reason: string): never => {
		console.error(`soak-addon: aborting segment — ${reason}`);
		flushPartial(`guard: ${reason}`, 1);
		throw new Error("unreachable: flushPartial exits");
	};

	let lastHeapDebugAtMs = 0;
	const intervalMs = Math.min(
		DEFAULT_SAMPLE_INTERVAL_MS,
		Math.max(5000, Math.floor((plan[0]?.durationMs ?? 45000) / 3)),
	);
	const lastPhaseEnd = Math.max(
		...plan.map((p) => p.startOffsetMs + p.durationMs),
	);
	const deadlineMs = Math.max(DURATION * 1000, lastPhaseEnd) + 180000;
	let draining = false;
	const { mainLoad, finalMetrics } = await observeCampaign(
		intervalMs,
		deadlineMs,
		async (kind) => {
			if ((samples.at(-1)?.ts_ms ?? -1) >= Date.now()) await sleep(2);
			const metrics = server.metricsSnapshot();
			peakSessions = Math.max(peakSessions, metrics.sessionsActive);
			peakStreams = Math.max(peakStreams, metrics.streamsActive);
			const procMem = readProcStatusMemMb();
			const committedMb = procMem ? procMem.rssAnonMb + procMem.vmSwapMb : null;
			const smapsMem = readSmapsRollupMb();
			const heapDebugDue =
				HEAP_DEBUG && Date.now() - lastHeapDebugAtMs >= HEAP_DEBUG_INTERVAL_MS;
			const jscStats = heapDebugDue ? getJscHeapStats() : null;
			samples.push({
				observation: draining ? "drain" : kind,
				ts_ms: Date.now(),
				phase: activePhase,
				// Charged metric (see getChargedMb): trend and recovery rules run
				// on what the OS charges, not on retained-arena RSS. Raw RSS is
				// recorded alongside for forensics (it is what the OOM-killer
				// sees).
				rss: getChargedMb(),
				rawRssMb: getRssMb(),
				heapUsedMb: getHeapUsedMb(),
				fd: await getFdCount(process.pid),
				sockets: await getSocketCount(process.pid),
				sessions: metrics.sessionsActive,
				streams: metrics.streamsActive,
				sessionTasks: metrics.sessionTasksActive,
				streamTasks: metrics.streamTasksActive,
				queued: metrics.queuedBytesGlobal,
				...(procMem && committedMb !== null
					? {
							rssAnonMb: procMem.rssAnonMb,
							vmSwapMb: procMem.vmSwapMb,
							committedMb,
						}
					: {}),
				...(smapsMem ?? {}),
				...(jscStats
					? {
							heapCapacityMb: jscStats.heapCapacity / (1024 * 1024),
							objectCount: jscStats.objectCount,
						}
					: {}),
			});
			if (jscStats) {
				lastHeapDebugAtMs = Date.now();
				const top = Object.entries(jscStats.objectTypeCounts)
					.sort((a, b) => b[1] - a[1])
					.slice(0, 40);
				appendFileSync(
					heapTypesOut,
					`${JSON.stringify({ ts_ms: Date.now(), phase: activePhase, heapUsedMb: getHeapUsedMb(), top: Object.fromEntries(top) })}\n`,
				);
			}
			appendFileSync(
				samplesOut,
				`${JSON.stringify(samples[samples.length - 1])}\n`,
			);
			if (
				COMMITTED_ABORT_MB > 0 &&
				committedMb !== null &&
				committedMb > COMMITTED_ABORT_MB
			) {
				abortRun(
					`committed memory ${committedMb.toFixed(0)}MB exceeded SOAK_COMMITTED_ABORT_MB=${COMMITTED_ABORT_MB}`,
				);
			}
			if (metrics.queuedBytesGlobal > DEFAULT_LIMITS.maxQueuedBytesGlobal) {
				abortRun(
					`queuedBytesGlobal ${metrics.queuedBytesGlobal} exceeded ${DEFAULT_LIMITS.maxQueuedBytesGlobal}`,
				);
			}
			if (
				RELIEF_INTERVAL_MS > 0 &&
				Date.now() - lastReliefAtMs >= RELIEF_INTERVAL_MS
			) {
				try {
					releaseNativeMemory();
				} catch {
					// Relief is best-effort.
				}
				Bun.gc(false);
				lastReliefAtMs = Date.now();
			}
		},
		async (capture) => {
			const phaseRunners = plan.map((phase) =>
				(async () => {
					await sleep(phase.startOffsetMs);
					const phaseStartedAtMs = Date.now();
					activePhase = phase.name;
					await capture("boundary");
					const notes: string[] = [];
					let pass = true;
					let load: LoadClientSummary | undefined;
					let rotationFingerprint: string | undefined;
					const phaseDurationSec = Math.max(
						5,
						Math.floor(phase.durationMs / 1000),
					);
					try {
						switch (phase.name) {
							case "steady-state":
								await sleep(Math.min(phase.durationMs, 90_000));
								break;
							case "overload":
								load = await runLoadClient(
									"soak-overload",
									[
										CLIENT_BIN,
										"--url",
										`https://127.0.0.1:${server.address.port}`,
										"--sessions",
										String(Math.max(50, Math.floor(SESSIONS * 0.6))),
										"--duration",
										String(phaseDurationSec),
										"--datagrams-per-sec",
										String(Math.max(DATAGRAMS_PER_SEC * 2, 1000)),
										"--streams-per-sec",
										String(Math.max(STREAMS_PER_SEC * 2, 10)),
										"--max-session-errors",
										String(
											Math.ceil(Math.max(50, Math.floor(SESSIONS * 0.6)) * 0.6),
										),
										"--max-datagram-errors",
										String(MAX_DATAGRAM_ERRORS * 2),
										// Depending on the profile, one source may exceed the
										// stream rate. Allow shedding without assuming it occurs.
										"--max-stream-errors",
										String(
											Math.ceil(
												Math.max(50, Math.floor(SESSIONS * 0.6)) *
													Math.max(STREAMS_PER_SEC * 2, 10) *
													phaseDurationSec *
													0.6,
											),
										),
									],
									phase.durationMs + 60_000,
								);
								// Keep session and datagram limits at 10% and 5%. Only
								// this phase permits up to 60% stream errors.
								pass = assertLoadSlo(load, notes, {
									streamErrorRateLimit: 0.6,
								});
								break;
							case "idle-peers":
								load = await runLoadClient(
									"soak-idle",
									[
										CLIENT_BIN,
										"--url",
										`https://127.0.0.1:${server.address.port}`,
										"--sessions",
										String(Math.max(20, Math.floor(SESSIONS * 0.2))),
										"--duration",
										String(phaseDurationSec),
										"--datagrams-per-sec",
										"0",
										"--streams-per-sec",
										"0",
										"--max-session-errors",
										String(Math.max(5, Math.ceil(SESSIONS * 0.1))),
										"--max-datagram-errors",
										"0",
										"--max-stream-errors",
										"0",
									],
									phase.durationMs + 60_000,
								);
								pass = assertLoadSlo(load, notes);
								break;
							case "reconnect-churn":
								load = await runLoadClient(
									"soak-reconnect",
									[
										CLIENT_BIN,
										"--mode",
										"reconnect",
										"--url",
										`https://127.0.0.1:${server.address.port}`,
										"--sessions",
										String(Math.max(40, Math.floor(SESSIONS * 0.35))),
										"--duration",
										String(phaseDurationSec),
										"--hold-ms",
										"1000",
										"--max-session-errors",
										String(
											Math.ceil(
												Math.max(40, Math.floor(SESSIONS * 0.35)) * 0.4,
											),
										),
										"--max-datagram-errors",
										String(MAX_DATAGRAM_ERRORS),
										"--max-stream-errors",
										String(MAX_STREAM_ERRORS),
									],
									phase.durationMs + 60_000,
								);
								pass = assertReconnectChurnSlo(load, notes);
								break;
							case "cert-rotation":
								rotationFingerprint = await rotateCertificate(server);
								load = await runLoadClient(
									"soak-post-rotation",
									[
										CLIENT_BIN,
										"--url",
										`https://127.0.0.1:${server.address.port}`,
										"--sessions",
										String(Math.max(30, Math.floor(SESSIONS * 0.25))),
										"--duration",
										String(phaseDurationSec),
										"--datagrams-per-sec",
										String(Math.max(50, Math.floor(DATAGRAMS_PER_SEC * 0.4))),
										"--streams-per-sec",
										String(Math.max(1, Math.floor(STREAMS_PER_SEC * 0.5))),
										"--max-session-errors",
										String(
											Math.ceil(
												Math.max(30, Math.floor(SESSIONS * 0.25)) * 0.4,
											),
										),
										"--max-datagram-errors",
										String(MAX_DATAGRAM_ERRORS),
										"--max-stream-errors",
										String(MAX_STREAM_ERRORS),
									],
									phase.durationMs + 60_000,
								);
								pass = assertLoadSlo(load, notes);
								break;
							default:
								break;
						}
					} catch (error) {
						pass = false;
						notes.push(error instanceof Error ? error.message : String(error));
					} finally {
						// Return allocator arenas and collect the JS heap before the
						// recovery window samples — the same relief the charged-metric
						// comparator applies, and a repeated in-soak exercise of the
						// releaseNativeMemory path (proven non-disruptive to live
						// sessions).
						try {
							releaseNativeMemory();
						} catch {
							// Release is best-effort during teardown races.
						}
						Bun.gc(true);
						phases.push({
							name: phase.name,
							startedAtMs: phaseStartedAtMs,
							endedAtMs: Date.now(),
							pass,
							notes,
							load,
							rotationFingerprint,
						});
						activePhase = phase.name + "-recovery";
						await sleep(1000);
						await capture("recovery");
						if (activePhase === phase.name + "-recovery")
							activePhase = "baseline";
					}
				})(),
			);

			const mainLoad = await runLoadClient(
				"soak-main",
				[
					CLIENT_BIN,
					"--url",
					`https://127.0.0.1:${server.address.port}`,
					"--sessions",
					String(SESSIONS),
					"--duration",
					String(DURATION),
					"--datagrams-per-sec",
					String(DATAGRAMS_PER_SEC),
					"--streams-per-sec",
					String(STREAMS_PER_SEC),
					"--max-session-errors",
					String(MAX_SESSION_ERRORS),
					"--max-datagram-errors",
					String(MAX_DATAGRAM_ERRORS),
					"--max-stream-errors",
					String(MAX_STREAM_ERRORS),
				],
				(DURATION + 60) * 1000,
			);
			const outcomes = await Promise.allSettled(phaseRunners);
			for (const outcome of outcomes)
				if (outcome.status === "rejected") abortRun(String(outcome.reason));
			phases.sort((a, b) => a.startedAtMs - b.startedAtMs);
			if (phases.length !== plan.length) abortRun("incomplete phase records");

			await sleep(5000);
			await capture("recovery");
			draining = true;
			activePhase = "shutdown";
			await server.close();
			await capture("drain");
			let finalMetrics = await snapshotRuntime(
				server,
				process.pid,
				peakSessions,
				peakStreams,
			);
			const drainDeadline = Date.now() + 60_000;
			while (
				(finalMetrics.sessionTasksActive >
					baselineMetrics.sessionTasksActive + TASK_RECOVERY_TOLERANCE ||
					finalMetrics.streamTasksActive >
						baselineMetrics.streamTasksActive + TASK_RECOVERY_TOLERANCE ||
					finalMetrics.queuedBytesGlobal >
						baselineMetrics.queuedBytesGlobal +
							QUEUE_RECOVERY_TOLERANCE_BYTES ||
					finalMetrics.fd > baselineMetrics.fd + FD_RECOVERY_TOLERANCE ||
					finalMetrics.sockets >
						baselineMetrics.sockets + SOCKET_RECOVERY_TOLERANCE ||
					finalMetrics.sessionsActive > baselineMetrics.sessionsActive ||
					finalMetrics.streamsActive > baselineMetrics.streamsActive) &&
				Date.now() < drainDeadline
			) {
				await sleep(500);
				finalMetrics = await snapshotRuntime(
					server,
					process.pid,
					peakSessions,
					peakStreams,
				);
			}

			await capture("drain");
			return { mainLoad, finalMetrics };
		},
		abortRun,
	);
	const endedAtMs = Date.now();
	const trend = evaluateTrendAndRecovery(
		samples,
		phases,
		DEFAULT_LIMITS.maxQueuedBytesGlobal,
	);
	const observedOperationCounts = computeSegmentObservedOperationCounts(
		mainLoad,
		phases,
	);
	const finalStateHash = sha256Hex({
		finalMetrics: summarizeRuntimeForHash(finalMetrics),
		mainLoad,
		phases,
		trend,
	});

	const segment: SegmentMetadata = {
		memoryMetric: MEMORY_METRIC,
		version: 1,
		status:
			assertLoadSlo(mainLoad, []) &&
			trend.pass &&
			REQUIRED_SEGMENT_OPERATION_CLASSES.every(
				(operationClass) => observedOperationCounts[operationClass] > 0,
			) &&
			finalMetrics.fd <= baselineMetrics.fd + FD_RECOVERY_TOLERANCE &&
			finalMetrics.sockets <=
				baselineMetrics.sockets + SOCKET_RECOVERY_TOLERANCE &&
			finalMetrics.sessionsActive <= baselineMetrics.sessionsActive &&
			finalMetrics.streamsActive <= baselineMetrics.streamsActive &&
			finalMetrics.sessionTasksActive <=
				baselineMetrics.sessionTasksActive + TASK_RECOVERY_TOLERANCE &&
			finalMetrics.streamTasksActive <=
				baselineMetrics.streamTasksActive + TASK_RECOVERY_TOLERANCE &&
			finalMetrics.queuedBytesGlobal <=
				baselineMetrics.queuedBytesGlobal + QUEUE_RECOVERY_TOLERANCE_BYTES
				? "pass"
				: "fail",
		mode: "segment",
		repoRoot: ROOT,
		segmentIndex,
		segmentCount,
		candidateCommit,
		actualCommit,
		candidateRef: process.env.SOAK_CANDIDATE_REF ?? null,
		seed,
		continuityTokenDigest: continuityDigest(rawContinuityToken),
		previousFinalHash,
		startedAtMs,
		endedAtMs,
		durationSeconds: DURATION,
		runnerType: process.env.SOAK_RUNNER_TYPE ?? "local",
		runnerMode: process.env.RUNNER_MODE ?? "local",
		runnerProfile: process.env.SOAK_PROFILE ?? "local",
		source: { head: actualCommit, dirty: gitTreeDirty() },
		// Only the Actions context may populate these; a local run records
		// nulls rather than inventing a dispatch identity.
		workflowSource: {
			ref: process.env.GITHUB_REF ?? null,
			sha: process.env.GITHUB_SHA ?? null,
		},
		h7Delivery: resolveH7Delivery(mainLoad),
		debugKnobs: {
			heapDebug: HEAP_DEBUG,
			heapDebugIntervalMs: HEAP_DEBUG_INTERVAL_MS,
			committedAbortMb: COMMITTED_ABORT_MB,
		},
		toolchain: {
			bun: Bun.version,
			rustc: readToolVersion("rustc", ["--version"]),
			cc: compilerIdentity(process.env.CC ?? "cc"),
			cxx: compilerIdentity(process.env.CXX ?? "c++"),
		},
		rates: {
			sessions: SESSIONS,
			datagramsPerSec: DATAGRAMS_PER_SEC,
			streamsPerSec: STREAMS_PER_SEC,
		},
		requiredOperationClasses: [...REQUIRED_SEGMENT_OPERATION_CLASSES],
		observedOperationCounts,
		thresholds: {
			maxSessionErrors: MAX_SESSION_ERRORS,
			maxDatagramErrors: MAX_DATAGRAM_ERRORS,
			maxStreamErrors: MAX_STREAM_ERRORS,
			rssTrendMaxRel: RSS_TREND_MAX_REL,
			rssTrendMinAbsMb: RSS_TREND_MIN_ABS_MB,
			rssCeilMb: RSS_CEIL_MB,
			maxGapMs: MAX_AGGREGATE_GAP_MS,
		},
		phasePlan: plan,
		baselineMetrics: {
			rssMb: baselineMetrics.rssMb,
			chargedMb: baselineMetrics.chargedMb,
			heapUsedMb: baselineMetrics.heapUsedMb,
			fd: baselineMetrics.fd,
			sockets: baselineMetrics.sockets,
			sessionsActive: baselineMetrics.sessionsActive,
			streamsActive: baselineMetrics.streamsActive,
			sessionTasksActive: baselineMetrics.sessionTasksActive,
			streamTasksActive: baselineMetrics.streamTasksActive,
			queuedBytesGlobal: baselineMetrics.queuedBytesGlobal,
		},
		mainLoad,
		phaseRecords: phases,
		trend,
		finalMetrics: {
			rssMb: finalMetrics.rssMb,
			chargedMb: finalMetrics.chargedMb,
			heapUsedMb: finalMetrics.heapUsedMb,
			fd: finalMetrics.fd,
			sockets: finalMetrics.sockets,
			sessionsActive: finalMetrics.sessionsActive,
			streamsActive: finalMetrics.streamsActive,
			sessionTasksActive: finalMetrics.sessionTasksActive,
			streamTasksActive: finalMetrics.streamTasksActive,
			queuedBytesGlobal: finalMetrics.queuedBytesGlobal,
			peakSessions: finalMetrics.peakSessions,
			peakStreams: finalMetrics.peakStreams,
		},
		samples,
		initialStateHash,
		finalStateHash,
		segmentHash: "",
	};
	const invalidEvidence = finalizeSoakSegment(segment);
	if (invalidEvidence)
		console.error("soak-addon: invalid evidence", invalidEvidence);
	writeFileSync(artifactsOut, JSON.stringify(segment, null, 2));
	const csvPath = artifactsOut.replace(/\.json$/, ".csv");
	writeFileSync(
		csvPath,
		[
			"ts_ms,phase,rss_mb,heap_used_mb,fd,sockets,sessions,streams,session_tasks,stream_tasks,queued_bytes",
			...samples.map((sample) =>
				[
					sample.ts_ms,
					sample.phase,
					sample.rss.toFixed(2),
					sample.heapUsedMb.toFixed(2),
					sample.fd,
					sample.sockets,
					sample.sessions,
					sample.streams,
					sample.sessionTasks,
					sample.streamTasks,
					sample.queued,
				].join(","),
			),
		].join("\n"),
	);

	if (segment.status !== "pass") {
		console.error(
			"soak-addon: FAIL",
			JSON.stringify(
				{
					artifact: basename(artifactsOut),
					mainLoadExit: mainLoad.exitCode,
					trendFailures: trend.failures,
					baselineMetrics: segment.baselineMetrics,
					finalMetrics: segment.finalMetrics,
					observedOperationCounts: segment.observedOperationCounts,
					phaseFailures: phases
						.filter((phase) => !phase.pass)
						.map((phase) => ({ name: phase.name, notes: phase.notes })),
				},
				null,
				2,
			),
		);
		await maybeProtectedDump();
		process.exit(1);
	}

	console.log(
		"soak-addon: PASS",
		JSON.stringify(
			{
				artifact: artifactsOut,
				continuityTokenDigest: segment.continuityTokenDigest,
				finalStateHash,
				segmentHash: segment.segmentHash,
				peakSessions,
				peakStreams,
			},
			null,
			2,
		),
	);

	initialTls?.cleanup();
	await maybeProtectedDump();
	// Explicit exit: the accept loops keep one pending read (plus the
	// idle-retry timer) alive per session by design, so the event loop no
	// longer drains on its own once the verdict is written. Relying on
	// natural drain hung the process indefinitely after printing PASS.
	process.exit(0);
}

/** Local forensics only (SOAK_PROTECTED_DUMP=1): post-teardown double full
 * GC, then dump surviving heap types and what native refs still root. */
async function maybeProtectedDump(): Promise<void> {
	if (process.env.SOAK_PROTECTED_DUMP !== "1") return;
	Bun.gc(true);
	await new Promise((r) => setTimeout(r, 2000));
	Bun.gc(true);
	const jsc = require("bun:jsc");
	const counts = jsc.heapStats().objectTypeCounts as Record<string, number>;
	const top = Object.entries(counts)
		.sort((a, b) => b[1] - a[1])
		.slice(0, 15);
	const prot = jsc.getProtectedObjects() as unknown[];
	const histo: Record<string, number> = {};
	for (const o of prot) {
		let key: string;
		try {
			key =
				o !== null && (typeof o === "object" || typeof o === "function")
					? ((o as { constructor?: { name?: string } })?.constructor?.name ??
						"<anon>")
					: typeof o;
		} catch {
			key = "<unprintable>";
		}
		histo[key] = (histo[key] ?? 0) + 1;
	}
	const probe = (
		__TESTING__ as unknown as {
			nativeAwaitProbeSnapshotForTests?: () => Record<string, number>;
		}
	).nativeAwaitProbeSnapshotForTests?.();
	console.log(
		"soak-addon: PROTECTED_DUMP",
		JSON.stringify(
			{
				postGcTopTypes: top,
				protectedCount: prot.length,
				protectedHisto: Object.entries(histo).sort((a, b) => b[1] - a[1]),
				awaitProbe: probe ?? "unavailable",
			},
			null,
			1,
		),
	);
}

export type H7HostedExpectations = {
	sha: string;
	batch: number;
	rssCeilMb: number;
	durationSeconds: number;
	seed: string;
	continuityToken: string;
	workflowRef: string;
};

const H7_TAG_PATTERN = /^refs\/tags\/h7-batch-delivery-[0-9a-f]{40}$/;
const H7_MIN_DELIVERY_RATIO = 0.95;
/** Dispatched circuit breaker. It gates RssAnon+VmSwap while `rssCeilMb`
 * gates the charged metric, so sitting above the ceiling is a margin
 * heuristic between two different metrics, not a guarantee that the breaker
 * cannot fire first. */
const H7_COMMITTED_ABORT_MB = 2200;
const H7_RATES = {
	sessions: 500,
	datagramsPerSec: 500,
	streamsPerSec: 5,
} as const;
/**
 * How far the recorded wall span may sit ABOVE the declared duration.
 *
 * The bound is asymmetric because a genuine run's span can never be short.
 * The sampler follows the workload through phase recovery and shutdown.
 * Hosted long profiles finish all phases before the main load ends. The
 * campaign deadline includes bounded client cleanup and drain. 300s leaves headroom
 * over that without admitting anything meaningful; a shorter-than-declared
 * span cannot legitimately occur at all, so the low side is exactly zero.
 */
const H7_SPAN_OVERHEAD_MAX_MS = 300_000;
/**
 * Minimum fraction of a full run's samples, AND of the wall span those samples
 * must actually cover. The charged-peak ceiling is a max over `samples`, so a
 * sampler that died early — or a hand-edited series bunched into one instant —
 * yields a cheap, meaningless peak. Counting rows is not enough: the series
 * has to span the run.
 */
const H7_MIN_SAMPLE_DENSITY = 0.8;
/**
 * Throughput floor, expressed per hour so it scales with the declared
 * duration: 500k/h is 1,000,000 for the 2h lane, i.e. ~139 datagrams/s.
 *
 * H7's whole claim is throughput, so an evidence contract for it must not
 * accept a run that carried nothing — `sent > 0` alone passes a two-hour run
 * that moved a single datagram at a 1/1 ratio. The number sits ~18x below the
 * 24h soak's observed ~2,477/s and ~90x below the pre-H7 server ceiling of
 * ~12,500/s, so it cannot false-red a real run while still catching a wedged
 * or degenerate one.
 */
const H7_MIN_DATAGRAMS_PER_HOUR = 500_000;

function expectExact(label: string, actual: unknown, expected: unknown): void {
	if (!Object.is(actual, expected)) {
		throw new Error(
			`${label}: expected ${JSON.stringify(expected)}, found ${JSON.stringify(actual)}`,
		);
	}
}

function readJsonFile<T>(label: string, path: string): T {
	const full = resolve(path);
	if (!existsSync(full)) throw new Error(`${label} ${full} does not exist`);
	try {
		return JSON.parse(readFileSync(full, "utf8")) as T;
	} catch (error) {
		throw new Error(`${label} ${full} is not parseable JSON: ${String(error)}`);
	}
}

/**
 * Bind a downloaded hosted-H7 campaign to the exact run that was
 * preregistered for it. Every field is checked against a supplied
 * expectation rather than against whatever the artifact happens to claim, and
 * anything missing, malformed, mismatched, or non-finite throws.
 *
 * The exact source SHA is what binds the already-documented symmetric
 * allocator-relief sampling; this verifier neither invokes nor relaxes it.
 */
export function verifyH7Hosted(
	aggregatePath: string,
	segmentPath: string,
	expectations: H7HostedExpectations,
): void {
	if (!/^[0-9a-f]{40}$/.test(expectations.sha)) {
		throw new Error("expected sha must be an exact lowercase 40-hex commit");
	}
	if (!H7_TAG_PATTERN.test(expectations.workflowRef)) {
		throw new Error(
			"expected workflow ref must be refs/tags/h7-batch-delivery-<40-hex>",
		);
	}
	expectExact(
		"expected workflow ref must name the expected commit",
		expectations.workflowRef,
		`refs/tags/h7-batch-delivery-${expectations.sha}`,
	);
	if (!Number.isInteger(expectations.batch)) {
		throw new Error("expected batch must be an integer");
	}
	if (
		!Number.isFinite(expectations.rssCeilMb) ||
		expectations.rssCeilMb <= 0 ||
		!Number.isInteger(expectations.durationSeconds) ||
		expectations.durationSeconds <= 0
	) {
		throw new Error("expected ceiling and duration must be positive numbers");
	}

	const segment = readJsonFile<SegmentMetadata>("segment", segmentPath);
	const aggregate = readJsonFile<AggregateSummary>("aggregate", aggregatePath);

	expectExact(
		"segment hash",
		segment.segmentHash,
		sha256Hex({ ...segment, segmentHash: undefined }),
	);
	expectExact(
		"aggregate hash",
		aggregate.aggregateHash,
		sha256Hex({ ...aggregate, aggregateHash: undefined }),
	);

	verifyH7Sampling(segment, expectations);

	// Re-running the real aggregator is what proves the downloaded aggregate
	// says nothing its segment does not; it also re-applies every structural
	// and cleanup-to-baseline guard aggregation already enforces.
	const rederived = aggregateSegments([segment]);
	if (
		JSON.stringify(canonicalize(rederived)) !==
		JSON.stringify(canonicalize(aggregate))
	) {
		throw new Error(
			"downloaded aggregate is not canonically equal to the one re-derived from its segment",
		);
	}

	expectExact("segment status", segment.status, "pass");
	expectExact(
		"segment candidateCommit",
		segment.candidateCommit,
		expectations.sha,
	);
	expectExact("segment actualCommit", segment.actualCommit, expectations.sha);
	expectExact(
		"aggregate candidateCommit",
		aggregate.candidateCommit,
		expectations.sha,
	);

	for (const [label, source] of [
		["segment", segment.source],
		["aggregate", aggregate.source],
	] as const) {
		expectExact(`${label} source head commit`, source.head, expectations.sha);
		expectExact(`${label} source tree cleanliness`, source.dirty, false);
	}
	for (const [label, workflowSource] of [
		["segment", segment.workflowSource],
		["aggregate", aggregate.workflowSource],
	] as const) {
		expectExact(
			`${label} workflowSource.sha`,
			workflowSource.sha,
			expectations.sha,
		);
		expectExact(
			`${label} workflowSource.ref`,
			workflowSource.ref,
			expectations.workflowRef,
		);
	}

	const tokenDigest = continuityDigest(expectations.continuityToken);
	for (const [label, document] of [
		["segment", segment],
		["aggregate", aggregate],
	] as const) {
		expectExact(`${label} seed`, document.seed, expectations.seed);
		expectExact(
			`${label} continuityTokenDigest`,
			document.continuityTokenDigest,
			tokenDigest,
		);
		expectExact(`${label} runnerType`, document.runnerType, "self-hosted");
		expectExact(`${label} runnerMode`, document.runnerMode, "dedicated");
		expectExact(
			`${label} runnerProfile`,
			document.runnerProfile,
			"h7-fixed-large",
		);
		for (const rate of [
			"sessions",
			"datagramsPerSec",
			"streamsPerSec",
		] as const) {
			expectExact(
				`${label} rates.${rate}`,
				document.rates[rate],
				H7_RATES[rate],
			);
		}
		expectExact(
			`${label} thresholds.rssCeilMb`,
			document.thresholds?.rssCeilMb,
			expectations.rssCeilMb,
		);
		const knobs = document.debugKnobs;
		if (!knobs) throw new Error(`${label} is missing its debug knobs`);
		expectExact(`${label} heapDebug`, knobs.heapDebug, false);
		expectExact(
			`${label} committedAbortMb breaker`,
			knobs.committedAbortMb,
			H7_COMMITTED_ABORT_MB,
		);
		const delivery = document.h7Delivery;
		expectExact(
			`${label} datagramBatchRequested`,
			delivery.datagramBatchRequested,
			String(expectations.batch),
		);
		expectExact(
			`${label} datagramBatchResolved`,
			delivery.datagramBatchResolved,
			expectations.batch,
		);
		expectExact(
			`${label} payloadDeliveryRequested`,
			delivery.payloadDeliveryRequested,
			null,
		);
		expectExact(
			`${label} payloadDeliveryResolved`,
			delivery.payloadDeliveryResolved,
			"arraybuffer",
		);
		expectExact(
			`${label} diagnosticsEnabled`,
			delivery.diagnosticsEnabled,
			false,
		);
	}

	expectExact("segment index", segment.segmentIndex, 1);
	expectExact("segment count", segment.segmentCount, 1);
	expectExact("aggregate segmentCount", aggregate.segmentCount, 1);
	expectExact(
		"aggregate expectedSegmentCount",
		aggregate.expectedSegmentCount,
		1,
	);
	expectExact(
		"segment durationSeconds",
		segment.durationSeconds,
		expectations.durationSeconds,
	);
	expectExact(
		"aggregate totalDurationSeconds",
		aggregate.totalDurationSeconds,
		expectations.durationSeconds,
	);

	expectExact(
		"segment diagnostics payload",
		segment.h7Delivery.diagnostics,
		null,
	);
	if (!segment.requiredOperationClasses.includes("datagram-echo")) {
		throw new Error(
			"segment did not require the datagram-echo operation class",
		);
	}
	if ((segment.observedOperationCounts["datagram-echo"] ?? 0) <= 0) {
		throw new Error("segment observed no datagram-echo operations");
	}

	const { datagramsSent, datagramsReceived } = segment.h7Delivery;
	if (!(datagramsSent > 0)) {
		throw new Error("segment recorded no datagrams sent");
	}
	const minimumDatagrams = Math.floor(
		(H7_MIN_DATAGRAMS_PER_HOUR * expectations.durationSeconds) / 3600,
	);
	for (const [label, sent] of [
		["segment", datagramsSent],
		["aggregate", aggregate.datagramsSent],
	] as const) {
		if (!Number.isFinite(sent) || sent < minimumDatagrams) {
			throw new Error(
				`${label} carried ${sent} datagrams, below the ${minimumDatagrams} throughput floor for ` +
					`a ${expectations.durationSeconds}s run (${H7_MIN_DATAGRAMS_PER_HOUR}/hour)`,
			);
		}
	}
	for (const [label, sent, received] of [
		["segment", datagramsSent, datagramsReceived],
		["aggregate", aggregate.datagramsSent, aggregate.datagramsReceived],
	] as const) {
		if (!Number.isFinite(sent) || !Number.isFinite(received) || sent <= 0) {
			throw new Error(`${label} datagram counters are not usable`);
		}
		const ratio = received / sent;
		if (!(ratio >= H7_MIN_DELIVERY_RATIO)) {
			throw new Error(
				`${label} delivery ratio ${ratio.toFixed(4)} is below ${H7_MIN_DELIVERY_RATIO}`,
			);
		}
	}

	if (!segment.trend.pass) {
		throw new Error(
			`segment charged trend/recovery guards failed: ${segment.trend.failures.join("; ")}`,
		);
	}
}

function verifyH7Sampling(
	segment: SegmentMetadata,
	expectations: H7HostedExpectations,
) {
	// The declared duration must be corroborated by the clock, not merely
	// asserted. Without this, everything downstream — including the charged
	// ceiling — could describe a run of any length at all.
	const wallSpanMs = segment.endedAtMs - segment.startedAtMs;
	if (!Number.isFinite(wallSpanMs) || wallSpanMs <= 0) {
		throw new Error("segment wall span is not a positive interval");
	}
	const declaredMs = expectations.durationSeconds * 1000;
	const spanDeltaMs = wallSpanMs - declaredMs;
	if (spanDeltaMs < 0) {
		throw new Error(
			`segment wall span ${(wallSpanMs / 1000).toFixed(0)}s is shorter than the declared ${expectations.durationSeconds}s, ` +
				"which a genuine run cannot be",
		);
	}
	if (spanDeltaMs > H7_SPAN_OVERHEAD_MAX_MS) {
		throw new Error(
			`segment wall span ${(wallSpanMs / 1000).toFixed(0)}s exceeds the declared ${expectations.durationSeconds}s ` +
				`by more than ${H7_SPAN_OVERHEAD_MAX_MS / 1000}s`,
		);
	}

	const periodic = segment.samples.filter(isPeriodic);
	if (periodic.length === 0) {
		throw new Error("segment carries no memory samples");
	}
	const expectedSamples =
		(expectations.durationSeconds * 1000) / DEFAULT_SAMPLE_INTERVAL_MS;
	const minimumSamples = Math.floor(expectedSamples * H7_MIN_SAMPLE_DENSITY);
	if (periodic.length < minimumSamples) {
		throw new Error(
			`segment carries ${periodic.length} memory samples, below the ${minimumSamples} required ` +
				`(${H7_MIN_SAMPLE_DENSITY * 100}% of the ${expectedSamples} a full ${expectations.durationSeconds}s run produces)`,
		);
	}
	// A count is not a density. The series must lie inside the run and actually
	// cover it, or a hand-edited artifact can carry a full row count that
	// describes no elapsed time at all. The harness awaits its poller before
	// reading endedAtMs, so no legitimate sample falls outside the span and no
	// grace is needed on either side.
	for (const sample of segment.samples) {
		if (
			!Number.isFinite(sample.ts_ms) ||
			sample.ts_ms < segment.startedAtMs ||
			sample.ts_ms > segment.endedAtMs
		) {
			throw new Error(
				`segment has a sample timestamped ${sample.ts_ms} outside the segment wall span ` +
					`[${segment.startedAtMs}, ${segment.endedAtMs}]`,
			);
		}
	}
	const firstSample = periodic[0];
	const lastSample = periodic[periodic.length - 1];
	if (!firstSample || !lastSample) {
		throw new Error("segment sample series is not indexable");
	}
	const seriesSpanMs = lastSample.ts_ms - firstSample.ts_ms;
	if (seriesSpanMs <= 0) {
		throw new Error(
			`segment sample series carries no elapsed time — all ${periodic.length} samples share one timestamp`,
		);
	}
	let previous = -Infinity;
	for (const { ts_ms } of segment.samples) {
		if (ts_ms <= previous)
			throw new Error("hosted sample timestamps must be strictly increasing");
		previous = ts_ms;
	}
	const minimumSeriesSpanMs = wallSpanMs * H7_MIN_SAMPLE_DENSITY;
	if (seriesSpanMs < minimumSeriesSpanMs) {
		throw new Error(
			`segment sample series spans ${(seriesSpanMs / 1000).toFixed(0)}s, under the ` +
				`${(minimumSeriesSpanMs / 1000).toFixed(0)}s required (${H7_MIN_SAMPLE_DENSITY * 100}% of the ` +
				`${(wallSpanMs / 1000).toFixed(0)}s wall span)`,
		);
	}
	let chargedPeakMb = 0;
	for (const sample of segment.samples) {
		if (!Number.isFinite(sample.rss)) {
			throw new Error("segment sample has a non-finite charged memory reading");
		}
		chargedPeakMb = Math.max(chargedPeakMb, sample.rss);
	}
	if (chargedPeakMb > expectations.rssCeilMb) {
		throw new Error(
			`charged memory peak ${chargedPeakMb.toFixed(1)}MB exceeded the ${expectations.rssCeilMb}MB ceiling`,
		);
	}
}

/** Every flag is required and single-valued; an unknown or repeated flag is a
 * malformed invocation, not something to ignore. */
function parseH7HostedArgs(argv: string[]): {
	aggregatePath: string;
	segmentPath: string;
	expectations: H7HostedExpectations;
} {
	const positional: string[] = [];
	const flags = new Map<string, string>();
	for (let index = 0; index < argv.length; index += 1) {
		const token = argv[index] ?? "";
		if (!token.startsWith("--")) {
			positional.push(token);
			continue;
		}
		const value = argv[index + 1];
		if (value === undefined || value.startsWith("--")) {
			throw new Error(`${token} requires a value`);
		}
		if (flags.has(token)) throw new Error(`${token} was supplied twice`);
		flags.set(token, value);
		index += 1;
	}
	if (positional.length !== 2) {
		throw new Error(
			"usage: verify-h7-hosted <aggregate-json> <segment-json> --sha <40-hex> --batch <int> --rss-ceil-mb <number> --duration-seconds <int> --seed <string> --continuity-token <string> --workflow-ref <ref>",
		);
	}
	const required = (name: string): string => {
		const value = flags.get(name);
		if (value === undefined) throw new Error(`${name} is required`);
		return value;
	};
	const integer = (name: string): number => {
		const raw = required(name);
		if (!/^\d+$/.test(raw)) {
			throw new Error(`${name} must be a decimal integer, found ${raw}`);
		}
		return Number(raw);
	};
	const known = new Set([
		"--sha",
		"--batch",
		"--rss-ceil-mb",
		"--duration-seconds",
		"--seed",
		"--continuity-token",
		"--workflow-ref",
	]);
	for (const flag of flags.keys()) {
		if (!known.has(flag)) throw new Error(`unknown flag ${flag}`);
	}
	const rssCeilMb = Number(required("--rss-ceil-mb"));
	if (!Number.isFinite(rssCeilMb)) {
		throw new Error("--rss-ceil-mb must be a finite number");
	}
	return {
		aggregatePath: positional[0] ?? "",
		segmentPath: positional[1] ?? "",
		expectations: {
			sha: required("--sha"),
			batch: integer("--batch"),
			rssCeilMb,
			durationSeconds: integer("--duration-seconds"),
			seed: required("--seed"),
			continuityToken: required("--continuity-token"),
			workflowRef: required("--workflow-ref"),
		},
	};
}

export function aggregateFromDisk(paths: string[]): AggregateSummary {
	const files = listSegmentFiles(paths);
	if (files.length === 0) throw new Error("no json files found to aggregate");
	const segments = files.map(
		(file) => JSON.parse(readFileSync(file, "utf8")) as SegmentMetadata,
	);
	return aggregateSegments(segments);
}

async function main(): Promise<void> {
	const [mode = "run", ...rest] = process.argv.slice(2);
	if (mode === "verify-h7-hosted") {
		const { aggregatePath, segmentPath, expectations } =
			parseH7HostedArgs(rest);
		verifyH7Hosted(aggregatePath, segmentPath, expectations);
		console.log("soak-addon: H7 hosted PASS");
		return;
	}
	if (mode === "verify-segment") {
		const [path] = rest;
		if (!path || rest.length !== 1)
			throw new Error("expected a single segment file");
		const segment = JSON.parse(readFileSync(path, "utf8")) as SegmentMetadata;
		validateSegment(segment);
		if (
			segment.segmentIndex === 1
				? segment.previousFinalHash !== null
				: typeof segment.previousFinalHash !== "string" ||
					!/^[0-9a-f]{64}$/.test(segment.previousFinalHash)
		)
			throw new Error("invalid segment predecessor");
		console.log(segment.finalStateHash);
		return;
	}
	if (mode === "aggregate") {
		const aggregate = aggregateFromDisk(
			rest.length > 0 ? rest : [join(ROOT, "tools/load")],
		);
		const outPath =
			process.env.SOAK_AGGREGATE_OUT ??
			join(
				ROOT,
				".release-evidence",
				`soak-aggregate-${aggregate.candidateCommit.slice(0, 12)}-${aggregate.segmentCount}x.json`,
			);
		ensureDirectory(resolve(outPath, ".."));
		writeFileSync(outPath, JSON.stringify(aggregate, null, 2));
		console.log(
			"soak-addon: aggregate PASS",
			JSON.stringify(
				{ outPath, aggregateHash: aggregate.aggregateHash },
				null,
				2,
			),
		);
		return;
	}
	await runSegment();
}

if (import.meta.main) {
	main().catch((error) => {
		console.error(error);
		process.exit(1);
	});
}
