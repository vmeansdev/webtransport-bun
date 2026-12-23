#!/usr/bin/env bun

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { hostname, release } from "node:os";
import { isIP } from "node:net";
import { dirname, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import {
	__TESTING__,
	createServer,
	DEFAULT_LIMITS,
	type MetricsSnapshot,
	releaseNativeMemory,
	type ServerSession,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../packages/webtransport/src/index.ts";
import { generateLocalhostCert } from "../../packages/webtransport/test/helpers/certs.ts";

import { checkPrimary, overloadClientFailures } from "./client-transcript.ts";
import { type LinuxRollup, parseRollup } from "./linux-residency.ts";

import { portLatency } from "./scale-latency.ts";

const ROOT = process.cwd();
// Override for containerized lanes where the repo mount carries a foreign
// platform's binary at the default path.
const CLIENT_BIN_OVERRIDE = process.env.LOAD_SCALE_CLIENT_BIN?.trim() || null;
const CLIENT_BIN_RELEASE =
	CLIENT_BIN_OVERRIDE ?? `${ROOT}/target/release/load-client`;
const CLIENT_BIN_DEBUG =
	CLIENT_BIN_OVERRIDE ?? `${ROOT}/target/debug/load-client`;
const DEFAULT_ARTIFACT_PATH = resolve(
	ROOT,
	".release-evidence/load/distributed-scale-artifact.json",
);
const DEFAULT_CLIENT_TARGET_HOST = "127.0.0.1";
const CHILD_EXIT_TIMEOUT_MS = 30_000;
const CHILD_TERMINATE_GRACE_MS = 2_000;
const CHILD_DRAIN_TIMEOUT_MS = 2_000;
const SERVER_CLOSE_TIMEOUT_MS = 10_000;
const RSS_BASELINE_POLICY =
	"service-ready-authoritative-cold-start-hard-diagnostic";
const RSS_AUTHORITATIVE_BASELINE = "service-ready" as const;
const RSS_COLD_START_DIAGNOSTIC_THRESHOLD = 1.25;
// The RSS warmup exists to pay one-time initialization costs, not to carry
// campaign load. Its workload is pinned here so the service-ready baseline
// cannot grow with config.sessions.
const WARMUP_WORKLOAD_PER_SERVER = {
	sessions: 1,
	streamsPerSec: 1,
	datagramsPerSec: 1,
} as const;

export class ReaderSequence {
	id = "";
	max = -1;
	// One bit per scheduled datagram keeps duplicate tracking bounded during RSS measurements.
	private seen: Uint8Array;
	constructor(private readonly scheduled: number) {
		this.seen = new Uint8Array(Math.ceil(scheduled / 8));
	}
	private decoder = new TextDecoder();
	accept(payload: Uint8Array, run: string) {
		const text = this.decoder.decode(payload);
		const match = /^([a-z0-9-]+):(0|[1-9]\d*):(0|[1-9]\d*):(0|[1-9]\d*)$/.exec(
			text,
		);
		const seq = Number(match?.[4]);
		const id = text.slice(0, text.lastIndexOf(":"));
		if (
			!match ||
			match[1] !== run ||
			!Number.isSafeInteger(seq) ||
			seq >= this.scheduled ||
			((this.seen[Math.floor(seq / 8)] ?? 0) & (1 << (seq % 8))) !== 0 ||
			(this.id && this.id !== id)
		)
			throw new Error("invalid or duplicate reader token");
		this.id = id;
		const byte = Math.floor(seq / 8);
		this.seen[byte] = (this.seen[byte] ?? 0) | (1 << (seq % 8));
		this.max = Math.max(this.max, seq);
	}
}
type ReaderCounts = Record<
	string,
	{
		expected: number;
		delivered: number;
		discarded: number;
		id?: string;
		max?: number;
	}
>;
// Workload evidence frozen at the drain seal. Producers may keep mutating the
// live counters after the seal; credit is evaluated only from this frozen
// copy, and the report adds an independent final copy plus deltas over the
// union of keys. Late activity must fail and never improves credit.
export type WorkloadEvidenceSnapshot = {
	probeBatchTail: number;
	serverDatagramSends: number;
	serverDatagramsReceived: number;
	readerCounts: ReaderCounts;
	serverDatagramsReceivedByPort: Record<string, number>;
	serverBidiStreamsOpened: number;
	serverUniStreamsOpened: number;
	serverStreamsAccepted: number;
	serverStreamsAcceptedByPort: Record<string, number>;
	serverDatagramErrors: number;
	serverStreamErrors: number;
};
export type WorkloadEvidenceDelta = {
	scalars: Record<string, number>;
	receivedByPort: Record<string, number>;
	acceptedByPort: Record<string, number>;
	readerRecords: Record<string, Record<string, number | string>>;
};
export type LateWorkloadReport = {
	final: WorkloadEvidenceSnapshot;
	delta: WorkloadEvidenceDelta;
	outstandingProducers: number;
	producerStatus: "settled" | "unknown";
	lateActivity: boolean;
};
export type ScaleWorkloadMode =
	| "probe"
	| "drain-all"
	| "single-reader"
	| "unread-pressure";

export type ClientLaunchConfig = {
	label: string;
	commandPrefix: string[];
	urlHost?: string;
};

export type ScaleCampaignConfig = {
	label: string;
	sessions: number;
	durationSec: number;
	serverCount: number;
	clientCount: number;
	basePort: number;
	datagramsPerSec: number;
	streamsPerSec: number;
	// Present only above 1, so an ungrouped run keeps its config and argv.
	datagramGroup?: number;
	workloadMode: ScaleWorkloadMode;
	minDeliveryRatio: number;
	minSuccessRate: number;
	maxRssMb: number;
	maxRecoveryRssRatio: number;
	maxFairnessGap: number;
	// Fraction of opened streams that may fail without failing the campaign.
	// Default 0 (release-grade evidence stays strict); the per-push CI lane
	// opts into a tiny budget because on a shared runner a couple of the
	// hundreds of probe streams occasionally take a STOP_SENDING under
	// concurrency — churn, not a defect. The RSS gate this lane exists for
	// is unaffected (it asserts charged-memory deltas, not probe delivery).
	maxStreamErrorRate: number;
	p99HandshakeMs: number;
	p99DatagramEnqueueMs: number;
	p99StreamOpenMs: number;
	minLiveSessions: number;
	minLiveSetHoldMs: number;
	minSourceIdentityCount: number;
	overloadSessionsPerServer: number;
	overloadRecoveryTimeoutMs: number;
	artifactPath: string;
	clientTargetHost?: string;
	clientLaunches?: ClientLaunchConfig[];
};

export type ClientSummary = {
	stdout?: string;
	evidenceError?: string;
	clientIndex: number;
	serverPort: number;
	requestedSessions: number;
	okSessions: number;
	sessionErrors: number;
	datagramsSent: number;
	skippedTicks?: number;
	expiredTicks?: number;
	lateSends?: number;
	maxScheduleLagNs?: number;
	maxSubmissionNs?: number;
	readerFinal?: string[];
	datagramErrors: number;
	streamsOpened: number;
	loadStreamsOpened?: number;
	streamErrors: number;
	successRate: number;
	exitCode: number;
	exitSignal: string | null;
	timedOut: boolean;
	forceKilled: boolean;
	stdoutDrainTimedOut: boolean;
	stderrDrainTimedOut: boolean;
	durationMs: number;
	stderr: string;
};

export type BoundedCommandResult = {
	stdout: string;
	stderr: string;
	exitCode: number;
	exitSignal: string | null;
	timedOut: boolean;
	forceKilled: boolean;
	stdoutDrainTimedOut: boolean;
	stderrDrainTimedOut: boolean;
	durationMs: number;
};

function normalizedClientLaunches(
	config: Pick<ScaleCampaignConfig, "clientLaunches" | "clientTargetHost">,
): ClientLaunchConfig[] {
	const fallbackHost =
		config.clientTargetHost?.trim() || DEFAULT_CLIENT_TARGET_HOST;
	const launches = config.clientLaunches ?? [
		{ label: "local", commandPrefix: [] },
	];
	return launches.map((launch, index) => ({
		label: launch.label?.trim() || `launch-${index}`,
		commandPrefix: Array.isArray(launch.commandPrefix)
			? launch.commandPrefix
			: [],
		urlHost: launch.urlHost?.trim() || fallbackHost,
	}));
}

export type FinalGauges = {
	sessionsActive: number;
	sessionTasksActive: number;
	streamTasksActive: number;
	handshakesInFlight: number;
	streamsActive: number;
	queuedBytesGlobal: number;
	rateLimitedCount: number;
	limitExceededCount: number;
};

export type MemorySample = {
	linuxRollup?: LinuxRollup;
	rssMb: number;
	heapUsedMb: number;
	externalMb: number;
	arrayBuffersMb: number;
	/** macOS phys_footprint (process-charged memory); null where unavailable. */
	physFootprintMb?: number | null;
};

export type AllocatorReliefTelemetry = {
	scope: "warmup" | "campaign";
	platform: string;
	applied: boolean;
	reportedBytesReleased: number | null;
	refusedReason: string | null;
};

/**
 * Shape a close result may resolve when an allocator-relief hook is wired.
 * The H1 relief wiring was reverted after its A/B disproof (see
 * crates/native/src/native_memory.rs), so current closes resolve void and
 * artifacts honestly record no relief; the telemetry path stays for any
 * future retry.
 */
type ServerCloseDiagnostics = {
	allocatorRelief: {
		platform: string;
		applied: boolean;
		reportedBytesReleased?: number | null;
		refusedReason?: string | null;
	} | null;
};

/**
 * Normalize what {@link WebTransportServer.close} resolved into artifact
 * telemetry. Older close paths resolve `void`; those report no relief rather
 * than a synthesized outcome.
 */
export function toAllocatorReliefTelemetry(
	scope: AllocatorReliefTelemetry["scope"],
	closeResult: ServerCloseDiagnostics | undefined | void,
): AllocatorReliefTelemetry | null {
	const relief = closeResult?.allocatorRelief;
	if (!relief) return null;
	return {
		scope,
		platform: relief.platform,
		applied: relief.applied === true,
		reportedBytesReleased: relief.reportedBytesReleased ?? null,
		refusedReason: relief.refusedReason ?? null,
	};
}

/** Require one successful warmup close report per warmed server. */
export function allocatorReliefApplied(
	entries: AllocatorReliefTelemetry[],
	serversWarmed: number,
): boolean {
	const reports = entries.filter((entry) => entry.scope === "warmup");
	return (
		serversWarmed > 0 &&
		reports.length === serversWarmed &&
		reports.every((entry) => entry.applied)
	);
}

export function warmupSessionsPerServer(): number {
	return WARMUP_WORKLOAD_PER_SERVER.sessions;
}

export function warmupWorkloadPerServer(): {
	sessions: number;
	streamsPerSec: number;
	datagramsPerSec: number;
} {
	return { ...WARMUP_WORKLOAD_PER_SERVER };
}

export function plannedWarmupSessions(config: ScaleCampaignConfig): number {
	return config.serverCount * warmupSessionsPerServer();
}

export function coldStartDiagnosticThreshold(
	config: Pick<ScaleCampaignConfig, "maxRecoveryRssRatio">,
): number {
	return Number.isFinite(config.maxRecoveryRssRatio) &&
		config.maxRecoveryRssRatio > 0
		? config.maxRecoveryRssRatio
		: RSS_COLD_START_DIAGNOSTIC_THRESHOLD;
}

function medianOf(values: number[]): number {
	const sorted = [...values].sort((a, b) => a - b);
	const middle = Math.floor(sorted.length / 2);
	const upper = sorted[middle] as number;
	if (sorted.length % 2 === 1) return upper;
	const lower = sorted[middle - 1] as number;
	// Finite values can overflow when added before division.
	const sum = lower + upper;
	return Number.isFinite(sum) ? sum / 2 : lower / 2 + upper / 2;
}

/**
 * A service-ready baseline that grows with campaign size is a loaded baseline:
 * the run measured its own workload instead of one-time initialization.
 */
export function assertWarmupNotLoaded(
	deltas: { sessions: number; coldToServiceReadyDeltaMb: number }[],
	toleranceMb = 1.0,
): string[] {
	if (!Number.isFinite(toleranceMb) || toleranceMb < 0 || toleranceMb > 1)
		return ["warmup baseline tolerance must be between 0 and 1 MiB"];
	const bySessions = new Map<number, number[]>();
	for (const delta of deltas) {
		if (!Number.isSafeInteger(delta?.sessions) || delta.sessions < 1)
			return ["warmup sessions must be a positive safe integer"];
		if (!Number.isFinite(delta.coldToServiceReadyDeltaMb))
			return ["warmup coldToServiceReadyDeltaMb must be finite"];
		const bucket = bySessions.get(delta.sessions) ?? [];
		bucket.push(delta.coldToServiceReadyDeltaMb);
		bySessions.set(delta.sessions, bucket);
	}
	if (bySessions.size < 2) {
		return [
			"warmup baseline scaling guard needs coldToServiceReadyDeltaMb samples from at least two session counts",
		];
	}
	if (!bySessions.has(4) || !bySessions.has(200))
		return ["warmup baseline requires both 4-session and 200-session samples"];
	const medians = [...bySessions.entries()]
		.map(([sessions, values]) => ({ sessions, median: medianOf(values) }))
		.sort((a, b) => a.sessions - b.sessions);
	const lowest = medians.reduce((min, entry) =>
		entry.median < min.median ? entry : min,
	);
	const highest = medians.reduce((max, entry) =>
		entry.median > max.median ? entry : max,
	);
	const spread = highest.median - lowest.median;
	if (spread > toleranceMb) {
		return [
			`warmup baseline scales with campaign size: coldToServiceReadyDeltaMb median ${lowest.median.toFixed(3)}MB at ${lowest.sessions} sessions vs ${highest.median.toFixed(3)}MB at ${highest.sessions} sessions (delta ${spread.toFixed(3)}MB exceeds ${toleranceMb.toFixed(3)}MB tolerance)`,
		];
	}
	return [];
}

export type RssWarmupTelemetry = {
	kind: "same-process-native-server-create-close" | "not-run";
	serverWarmupCycles: number;
	serversWarmed: number;
	sameProcess: boolean;
	streamStackWarmed: boolean;
	streamWarmupSessions: number;
	streamWarmupStreamsOpened: number;
	datagramStackWarmed: boolean;
	datagramWarmupSessions: number;
	datagramWarmupDatagramsReceived: number;
	nativeClientPrewarmed: false;
	allocatorReliefApplied: boolean;
	processRestarted: false;
};

/**
 * macOS cap for the cold-start residency delta, in MB of charged memory.
 * Derived 2026-08-03 from macOS `footprint`-tool accounting of the platform
 * floors that survive a fully drained close and cannot be released by the
 * process — fixed BEFORE the acceptance runs, per review:
 *   one-time runtime init (measured serviceReady-cold band)  2.0
 *   kernel page tables (never shrink after peak mappings)    0.8
 *   thread stacks inside pool keep-alive windows             1.3
 *   allocator metadata floors                                0.5
 *   JSC/bmalloc steady-state growth (Bun runtime, not ours)  1.5
 *   ------------------------------------------------------  ----
 *   cap                                                      6.1
 * The delta form replaces a ratio whose ~20 MB denominator made the verdict
 * flip on cold-sample noise. The ratio is still recorded as informational.
 */
export const COLD_RESIDENCY_DELTA_CAP_MB_DARWIN = 6.1;

/**
 * Linux cap for the same delta. The macOS figure cannot be reused because the
 * two charged metrics measure different things: macOS `phys_footprint` excludes
 * clean file-backed pages, while the Linux analog (smaps_rollup Rss minus
 * LazyFree) counts every resident text page of the executable and its shared
 * objects. A campaign therefore *charges* Linux for code the kernel demand-pages
 * in as new paths execute — evictable, shared, and not process-retained.
 *
 * Derived 2026-08-03 from an in-process /proc/<pid>/smaps diff bracketing the
 * exact cold and postClose sample points of a 20-session 1000 dgm/s 10s
 * drain-all campaign (aarch64 container, Bun + release native addon). Measured
 * charged delta over that bracket was 12.01 MB against a harness-reported
 * 11.88 MB, i.e. the categories below account for the delta in full:
 *   bun executable text + rodata paged in (r-xp 5.50, r--p 0.12)    6.0
 *   webtransport-native .node text paged in (r-xp 2.48)             2.8
 *   libc and other shared-object text paged in (0.19)               0.3
 *   anonymous growth: JSC/JIT, allocator arenas, +3 thread stacks
 *     (large-map 1.23 + small-map 2.48 = 3.71 measured)             4.0
 *   -----------------------------------------------------------  ----
 *   cap                                                            13.1
 * Kernel page tables are deliberately NOT a component: VmPTE grew 0.047 MB
 * over the same bracket, and page tables are not counted in Rss, so they fall
 * outside the charged metric this diagnostic judges.
 *
 * Each component is the measured value rounded up for run-to-run variance
 * (three campaigns spanned 11.25-11.88 MB of delta), not fitted to any single
 * observation. The demand-paged-text terms dominate and are a metric artifact:
 * making the Linux charged metric exclude clean file-backed pages would be the
 * real parity fix and would shrink this cap toward the macOS one.
 */
export const COLD_RESIDENCY_DELTA_CAP_MB_LINUX = 13.1;

/**
 * Platform-resolved cap. Unknown platforms fall back to the smallest
 * registered cap, so an unmeasured platform is judged conservatively rather
 * than being handed Linux's demand-paging allowance.
 */
export function coldResidencyDeltaCapMb(
	platform: NodeJS.Platform = process.platform,
): number {
	if (platform === "darwin") return COLD_RESIDENCY_DELTA_CAP_MB_DARWIN;
	if (platform === "linux") return COLD_RESIDENCY_DELTA_CAP_MB_LINUX;
	return Math.min(
		COLD_RESIDENCY_DELTA_CAP_MB_DARWIN,
		COLD_RESIDENCY_DELTA_CAP_MB_LINUX,
	);
}

export type ColdStartDiagnostic = {
	status: "pass" | "review-required" | "aborted";
	/** postClose charged memory minus coldStart charged memory. */
	deltaMb: number | null;
	/** Pre-registered platform-floor cap the delta is judged against. */
	capMb: number;
	/** Informational legacy ratio (postClose/coldStart, charged metric). */
	ratio: number | null;
	threshold: number;
	reason: string;
};

export type MemoryTelemetry = {
	coldStart: MemorySample;
	serviceReady: MemorySample;
	recoveryBaseline: MemorySample;
	peak: MemorySample;
	preClose: MemorySample;
	postClose: MemorySample;
	coldStartRssMb: number;
	serviceReadyRssMb: number;
	finalRssMb: number;
	/**
	 * Authoritative recovery ratios, computed on charged memory (macOS
	 * phys_footprint; rss fallback elsewhere — strictly conservative).
	 */
	coldStartRecoveryRatio: number | null;
	serviceReadyRecoveryRatio: number | null;
	/** Same ratios on raw rss, always disclosed alongside the charged ones. */
	coldStartRecoveryRatioRss: number | null;
	serviceReadyRecoveryRatioRss: number | null;
	/** Which metric fed the authoritative ratios for this artifact. */
	chargedMetric: "phys-footprint" | "smaps-lazyfree" | "rss-fallback";
	coldToServiceReadyDeltaMb: number;
	serviceReadyToPostCloseDeltaMb: number;
	allocatorRelief: AllocatorReliefTelemetry[];
	warmup: RssWarmupTelemetry;
	coldStartDiagnostic: ColdStartDiagnostic;
};

/** Charged memory for a sample: what the OS bills the process. */
export function chargedMb(sample: MemorySample): number {
	return sample.physFootprintMb ?? sample.rssMb;
}

export type NativeOwnerSnapshot = {
	available: boolean;
	sessionRegistryEntries: number;
	trackedTasks: number;
	rateLimitEntries: number;
	bidiHandlesLive: number;
	uniSendHandlesLive: number;
	uniRecvHandlesLive: number;
};

type NativeOwnerMetricSample = Pick<
	MetricsSnapshot,
	| "nativeSessionRegistryEntries"
	| "nativeTrackedTasks"
	| "nativeRateLimitEntries"
	| "nativeBidiHandlesLive"
	| "nativeUniSendHandlesLive"
	| "nativeUniRecvHandlesLive"
>;

function aggregateNativeOwnerSnapshot(
	snapshots: NativeOwnerMetricSample[],
): NativeOwnerSnapshot {
	const values = snapshots.map((snapshot) => [
		snapshot.nativeSessionRegistryEntries,
		snapshot.nativeTrackedTasks,
		snapshot.nativeRateLimitEntries,
		snapshot.nativeBidiHandlesLive,
		snapshot.nativeUniSendHandlesLive,
		snapshot.nativeUniRecvHandlesLive,
	]);
	const available =
		values.length > 0 &&
		values.every((entry) =>
			entry.every(
				(value) =>
					typeof value === "number" && Number.isFinite(value) && value >= 0,
			),
		);
	return {
		available,
		sessionRegistryEntries: values.reduce(
			(sum, [registryEntries]) => sum + (registryEntries ?? 0),
			0,
		),
		trackedTasks: values.reduce(
			(sum, [, trackedTasks]) => sum + (trackedTasks ?? 0),
			0,
		),
		rateLimitEntries: values.reduce(
			(sum, [, , rateLimitEntries]) => sum + (rateLimitEntries ?? 0),
			0,
		),
		bidiHandlesLive: values.reduce(
			(sum, [, , , bidiHandlesLive]) => sum + (bidiHandlesLive ?? 0),
			0,
		),
		uniSendHandlesLive: values.reduce(
			(sum, [, , , , uniSendHandlesLive]) => sum + (uniSendHandlesLive ?? 0),
			0,
		),
		uniRecvHandlesLive: values.reduce(
			(sum, [, , , , , uniRecvHandlesLive]) => sum + (uniRecvHandlesLive ?? 0),
			0,
		),
	};
}

export function buildNativeOwnerTelemetry(
	preCloseSnapshots: NativeOwnerMetricSample[],
	postCloseSnapshots: NativeOwnerMetricSample[],
) {
	return {
		preClose: aggregateNativeOwnerSnapshot(preCloseSnapshots),
		postClose: aggregateNativeOwnerSnapshot(postCloseSnapshots),
	};
}

function validateMemoryReading(sample: MemorySample): void {
	for (const key of [
		"rssMb",
		"heapUsedMb",
		"externalMb",
		"arrayBuffersMb",
		"physFootprintMb",
	] as const) {
		const value = sample[key];
		if (key === "physFootprintMb" && value == null) continue;
		if (
			typeof value !== "number" ||
			!Number.isFinite(value) ||
			value < 0 ||
			value * 1024 * 1024 > Number.MAX_SAFE_INTEGER
		)
			throw new Error("invalid memory reading: " + key);
	}
}

function requireConsistentCharge(samples: MemorySample[]): void {
	for (const sample of samples) validateMemoryReading(sample);
	const available = samples.filter((s) => s.physFootprintMb != null).length;
	if (available > 0 && available < samples.length)
		throw new Error("mixed charged-memory sources in comparator readings");
}

export function buildMemoryTelemetry(input: {
	coldStart: MemorySample;
	serviceReady: MemorySample;
	peak: MemorySample;
	preClose: MemorySample;
	postClose: MemorySample;
	warmup?: RssWarmupTelemetry;
	allocatorRelief?: AllocatorReliefTelemetry[];
	coldStartDiagnosticThreshold?: number;
	aborted?: boolean;
}): MemoryTelemetry {
	const comparatorSamples = [
		input.coldStart,
		input.serviceReady,
		input.preClose,
		input.postClose,
	];
	requireConsistentCharge(comparatorSamples);
	validateMemoryReading(input.peak);
	const chargedRatio = (baseline: MemorySample): number | null =>
		!input.aborted && chargedMb(baseline) > 0
			? Number((chargedMb(input.postClose) / chargedMb(baseline)).toFixed(4))
			: null;
	const rssRatio = (baseline: MemorySample): number | null =>
		!input.aborted && baseline.rssMb > 0
			? Number((input.postClose.rssMb / baseline.rssMb).toFixed(4))
			: null;
	const coldStartRecoveryRatio = chargedRatio(input.coldStart);
	const serviceReadyRecoveryRatio = chargedRatio(input.serviceReady);
	const coldStartRecoveryRatioRss = rssRatio(input.coldStart);
	const serviceReadyRecoveryRatioRss = rssRatio(input.serviceReady);
	const chargedMetric: MemoryTelemetry["chargedMetric"] =
		comparatorSamples.every((s) => s.physFootprintMb != null)
			? process.platform === "linux"
				? "smaps-lazyfree"
				: "phys-footprint"
			: "rss-fallback";
	const threshold =
		input.coldStartDiagnosticThreshold ?? RSS_COLD_START_DIAGNOSTIC_THRESHOLD;
	const coldResidencyDeltaMb = input.aborted
		? null
		: Number(
				(chargedMb(input.postClose) - chargedMb(input.coldStart)).toFixed(3),
			);
	const capMb = coldResidencyDeltaCapMb();
	const coldStartDiagnosticStatus = input.aborted
		? "aborted"
		: coldResidencyDeltaMb != null && coldResidencyDeltaMb <= capMb
			? "pass"
			: "review-required";
	const allocatorRelief = input.allocatorRelief ?? [];
	const warmup: RssWarmupTelemetry = input.warmup ?? {
		kind: "not-run",
		serverWarmupCycles: 0,
		serversWarmed: 0,
		sameProcess: false,
		streamStackWarmed: false,
		streamWarmupSessions: 0,
		streamWarmupStreamsOpened: 0,
		datagramStackWarmed: false,
		datagramWarmupSessions: 0,
		datagramWarmupDatagramsReceived: 0,
		nativeClientPrewarmed: false,
		allocatorReliefApplied: false,
		processRestarted: false,
	};
	return {
		coldStart: input.coldStart,
		serviceReady: input.serviceReady,
		recoveryBaseline: input.serviceReady,
		peak: input.peak,
		preClose: input.preClose,
		postClose: input.postClose,
		coldStartRssMb: input.coldStart.rssMb,
		serviceReadyRssMb: input.serviceReady.rssMb,
		finalRssMb: input.postClose.rssMb,
		coldStartRecoveryRatio,
		serviceReadyRecoveryRatio,
		coldStartRecoveryRatioRss,
		serviceReadyRecoveryRatioRss,
		chargedMetric,
		coldToServiceReadyDeltaMb: Number(
			(chargedMb(input.serviceReady) - chargedMb(input.coldStart)).toFixed(3),
		),
		serviceReadyToPostCloseDeltaMb: Number(
			(chargedMb(input.postClose) - chargedMb(input.serviceReady)).toFixed(3),
		),
		allocatorRelief,
		warmup: {
			...warmup,
			allocatorReliefApplied:
				input.allocatorRelief !== undefined
					? allocatorReliefApplied(allocatorRelief, warmup.serversWarmed)
					: warmup.allocatorReliefApplied,
		},
		coldStartDiagnostic: {
			status: coldStartDiagnosticStatus,
			deltaMb: coldResidencyDeltaMb,
			capMb,
			ratio: coldStartRecoveryRatio,
			threshold,
			reason:
				coldStartDiagnosticStatus === "pass"
					? "cold-start residency delta stayed within the pre-registered platform-floor cap"
					: coldStartDiagnosticStatus === "aborted"
						? "campaign aborted before memory evidence was collected"
						: "cold-start residency delta exceeded the pre-registered platform-floor cap and requires explicit release review",
		},
	};
}

export type SourceIdentityProof = {
	kind: "server-observed-peer-ip";
	environment: "none-observed" | "loopback-only" | "external-observed";
	identities: string[];
	prefixes: string[];
	sourceIdentityCount: number;
	sourcePrefixCount: number;
};

export type OverloadEvidence = {
	recoverySamples?: { elapsedMs: number; gauges: FinalGauges }[];
	attemptedSessions: number;
	acceptedSessions: number;
	rejectedSessions: number;
	limitExceededDelta: number;
	rateLimitedDelta: number;
	admissionShedCount: number;
	steadyStateBeforeOverload: FinalGauges;
	postOverloadGauges: FinalGauges;
	/** The sampled tuple that met the steady-state baseline, null if none did. */
	recoveredGauges: FinalGauges | null;
	/** Wall time spent waiting for that recovered sample. */
	recoveryDurationMs: number;
};

export type RunSummary = {
	scenario?: "grouped-datagrams";
	datagramGroup?: number;
	serverEndpoints?: { host: string; port: number }[];
	/** Raw pre-close snapshots used to independently replay per-port latency. */
	latencySnapshotsByPort?: {
		port: number;
		handshake: MetricsSnapshot["handshakeLatency"];
		datagramEnqueue: MetricsSnapshot["datagramEnqueueLatency"];
		streamOpen: MetricsSnapshot["streamOpenLatency"];
	}[];
	/** Server latency histograms include setup probes. They cannot establish
	 * sustained inbound latency or delivery to an application. */
	trafficAttribution?: {
		serverLatencyScope: "campaign-including-setup";
		clientWorkload: ReturnType<typeof measuredClientTraffic>[];
	};
	latencyByPort?: Record<
		"handshake" | "datagramEnqueue" | "streamOpen",
		ReturnType<typeof portLatency>["evidence"]
	>;
	rampMs?: number;
	label: string;
	sessions: number;
	durationSec: number;
	serverCount: number;
	clientCount: number;
	totalRequestedSessions: number;
	totalOkSessions: number;
	globalSuccessRate: number;
	fairnessGap: number;
	peakLiveSessions: number;
	peakStreams: number;
	peakQueuedBytesGlobal: number;
	peakRssMb: number;
	finalRssMb: number;
	serverDatagramSends: number;
	probeBatchTail?: number;
	serverDatagramsReceived: number;
	readerCounts?: ReaderCounts;
	serverDatagramsReceivedByPort: Record<string, number>;
	serverBidiStreamsOpened: number;
	serverUniStreamsOpened: number;
	serverStreamsAccepted: number;
	serverStreamsAcceptedByPort: Record<string, number>;
	serverDatagramErrors: number;
	serverStreamErrors: number;
	lateWorkload?: LateWorkloadReport;
	sourceIdentityCount: number;
	sourcePrefixCount: number;
	sourceIdentityProof: SourceIdentityProof;
	liveSetHeldMs: number;
	admissionShedCount: number;
	overloadEvidence: OverloadEvidence;
	overloadClientSummaries: ClientSummary[];
	closeDurationMs: number;
	finalGauges: FinalGauges;
	memory: MemoryTelemetry;
	nativeOwnerTelemetry: ReturnType<typeof buildNativeOwnerTelemetry>;
	p99HandshakeMs: number | null;
	p99DatagramEnqueueMs: number | null;
	p99StreamOpenMs: number | null;
	clientSummaries: ClientSummary[];
	failures: string[];
	reviewRequired: string[];
};

type BoundedCommandOptions = {
	cwd?: string;
	env?: Record<string, string>;
	outerTimeoutMs?: number;
	terminateGraceMs?: number;
	drainTimeoutMs?: number;
};

type StreamCaptureController = {
	promise: Promise<{ text: string; ended: boolean }>;
	abort: () => void;
};

type ProbeBidiStream = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
	[WT_RESET]?: (code?: number) => void;
	[WT_STOP_SENDING]?: (code?: number) => void;
};

type ProbeUniStream = ReadableStream<Uint8Array> & {
	[WT_STOP_SENDING]?: (code?: number) => void;
};

function isExpectedProbeControlError(error: unknown): boolean {
	const text =
		error && typeof error === "object" && "code" in error
			? String((error as { code?: unknown }).code)
			: String(error);
	return text === "E_STOP_SENDING" || text === "E_STREAM_RESET";
}

async function endWritableProbe(
	writable: Pick<NodeJS.WritableStream, "end" | "once">,
	chunk: Uint8Array,
): Promise<void> {
	await new Promise<void>((resolve, reject) => {
		let settled = false;
		writable.once("finish", () => {
			if (!settled) {
				settled = true;
				resolve();
			}
		});
		writable.once("error", (error: Error) => {
			if (!settled) {
				settled = true;
				reject(error);
			}
		});
		writable.end(Buffer.from(chunk));
	});
}

async function readFirstChunkBeforeDeadline(
	readable: ReadableStream<Uint8Array>,
	deadlineMs: number,
): Promise<Buffer | null> {
	const reader = readable.getReader();
	let timedOut = false;
	try {
		const result = await nextBeforeDeadline(reader.read(), deadlineMs);
		if (!result) {
			timedOut = true;
			return null;
		}
		if (result.done) return null;
		return Buffer.from(result.value);
	} finally {
		if (timedOut) {
			await Promise.race([reader.cancel(), Bun.sleep(100)]).catch(
				() => undefined,
			);
		}
		try {
			reader.releaseLock();
		} catch {
			// Teardown can race lock release.
		}
	}
}

async function settleProbeReadable(
	readable: ReadableStream<Uint8Array>,
): Promise<void> {
	const reader = readable.getReader();
	try {
		await reader.cancel().catch(() => undefined);
	} finally {
		try {
			reader.releaseLock();
		} catch {
			// Teardown can race lock release.
		}
	}
}

async function writeProbePayload(
	writable: WritableStream<Uint8Array>,
	payload: Uint8Array,
): Promise<void> {
	const writer = writable.getWriter();
	void writer.closed.catch(() => undefined);
	try {
		await awaitWithTimeout("probe stream write", writer.write(payload), 5000);
		await awaitWithTimeout("probe stream close", writer.close(), 5000);
	} finally {
		writer.releaseLock();
	}
}

async function handleProbeBidiStream(
	stream: ProbeBidiStream,
	deadlineMs: number,
): Promise<void> {
	let explicitResetCode: number | undefined;
	let forceReset = false;
	try {
		const payload = await readFirstChunkBeforeDeadline(
			stream.readable,
			deadlineMs,
		);
		if (!payload) {
			forceReset = true;
			return;
		}
		const text = payload.toString("utf8");
		if (text.startsWith("probe:bidi-reset:")) {
			explicitResetCode = 42;
			return;
		}
		if (text.startsWith("probe:bidi-echo:")) {
			await writeProbePayload(stream.writable, payload);
			return;
		}
		if (text.startsWith("load:bidi:")) {
			forceReset = true;
			const writer = stream.writable.getWriter();
			void writer.closed.catch(() => undefined);
			try {
				await awaitWithTimeout("load bidi close", writer.close(), 5000);
			} finally {
				writer.releaseLock();
			}
		}
	} finally {
		// Probe mode intentionally reads one payload, but it must still cancel
		// the readable half before releasing the wrapper. Otherwise every
		// half-open bidi keeps a native read handle alive until process exit.
		if (explicitResetCode !== undefined) {
			stream[WT_RESET]?.(explicitResetCode);
		} else if (forceReset) {
			// A one-shot load/timeout probe has no peer-side readable contract to
			// preserve. Issue the terminal reset directly so a late Node pull cannot
			// keep the native handle alive after the wrapper is released.
			stream[WT_RESET]?.(0);
		}
		await settleProbeReadable(stream.readable);
	}
}

async function runNativeProbeStreamHandlers(
	session: ServerSession & {
		__handleIncomingBidiProbe: () => Promise<boolean>;
		__handleIncomingUniProbe: () => Promise<number>;
		__enableIncomingBidiDiscard: () => void;
		__enableIncomingUniDiscard: () => void;
	},
	deadlineMs: number,
	onStream: () => void,
	onBidiOpened: () => void,
	onUniOpened: () => void,
): Promise<void> {
	const bidiProbes = (async () => {
		for (let index = 0; index < 2; index += 1) {
			const accepted = await nextBeforeDeadline(
				session.__handleIncomingBidiProbe(),
				deadlineMs,
			);
			if (accepted !== true) return false;
			onStream();
			onBidiOpened();
		}
		return true;
	})();
	const uniProbes = (async () => {
		for (let index = 0; index < 2; index += 1) {
			const result = await nextBeforeDeadline(
				session.__handleIncomingUniProbe(),
				deadlineMs,
			);
			if (result === null || result < 1) return false;
			onStream();
			if (result >= 2) onUniOpened();
		}
		return true;
	})();
	const [bidiReady, uniReady] = await Promise.all([bidiProbes, uniProbes]);
	if (!bidiReady || !uniReady) {
		throw new Error(
			`native ordered probe phase incomplete (bidi=${bidiReady}, uni=${uniReady})`,
		);
	}
	session.__enableIncomingBidiDiscard();
	session.__enableIncomingUniDiscard();
}

async function handleProbeUniStream(
	stream: ProbeUniStream,
	session: ServerSession,
	deadlineMs: number,
	onUniOpened: () => void,
): Promise<void> {
	try {
		const payload = await readFirstChunkBeforeDeadline(stream, deadlineMs);
		if (!payload) return;
		const text = payload.toString("utf8");
		if (text.startsWith("probe:uni-stop:")) {
			stream[WT_STOP_SENDING]?.(0);
			return;
		}
		if (text.startsWith("probe:uni-echo:")) {
			const writable = await session.createUnidirectionalStream();
			onUniOpened();
			await awaitWithTimeout(
				"probe uni echo",
				endWritableProbe(writable, payload),
				5000,
			);
		}
	} finally {
		// As with bidi probes, dispose the read half after the one-shot payload.
		stream[WT_STOP_SENDING]?.(0);
		await settleProbeReadable(stream);
	}
}

export async function runProbeStreamHandlers(
	session: ServerSession,
	deadlineMs: number,
	onStream: () => void,
	onBidiOpened: () => void,
	onUniOpened: () => void,
): Promise<void> {
	const nativeSession = session as ServerSession & {
		__handleIncomingBidiProbe?: () => Promise<boolean>;
		__handleIncomingUniProbe?: () => Promise<number>;
		__enableIncomingBidiDiscard?: () => void;
		__enableIncomingUniDiscard?: () => void;
	};
	if (
		typeof nativeSession.__handleIncomingBidiProbe === "function" &&
		typeof nativeSession.__handleIncomingUniProbe === "function" &&
		typeof nativeSession.__enableIncomingBidiDiscard === "function" &&
		typeof nativeSession.__enableIncomingUniDiscard === "function"
	) {
		return runNativeProbeStreamHandlers(
			nativeSession as ServerSession & {
				__handleIncomingBidiProbe: () => Promise<boolean>;
				__handleIncomingUniProbe: () => Promise<number>;
				__enableIncomingBidiDiscard: () => void;
				__enableIncomingUniDiscard: () => void;
			},
			deadlineMs,
			onStream,
			onBidiOpened,
			onUniOpened,
		);
	}
	const bidiReader = session.incomingBidirectionalStreams.getReader();
	const uniReader = session.incomingUnidirectionalStreams.getReader();
	const tasks: Promise<void>[] = [];
	const taskErrors: unknown[] = [];
	const acceptBidi = (async () => {
		try {
			while (Date.now() < deadlineMs) {
				const result = await nextBeforeDeadline(bidiReader.read(), deadlineMs);
				if (!result || result.done) break;
				onStream();
				onBidiOpened();
				const task = handleProbeBidiStream(
					result.value as ProbeBidiStream,
					deadlineMs,
				);
				tasks.push(
					task.catch((error) => {
						if (!isExpectedProbeControlError(error)) taskErrors.push(error);
					}),
				);
			}
		} finally {
			await bidiReader.cancel().catch(() => undefined);
			try {
				bidiReader.releaseLock();
			} catch {
				// Teardown can race lock release.
			}
		}
	})();
	const acceptUni = (async () => {
		try {
			while (Date.now() < deadlineMs) {
				const result = await nextBeforeDeadline(uniReader.read(), deadlineMs);
				if (!result || result.done) break;
				onStream();
				const task = handleProbeUniStream(
					result.value as ProbeUniStream,
					session,
					deadlineMs,
					onUniOpened,
				);
				tasks.push(
					task.catch((error) => {
						if (!isExpectedProbeControlError(error)) taskErrors.push(error);
					}),
				);
			}
		} finally {
			await uniReader.cancel().catch(() => undefined);
			try {
				uniReader.releaseLock();
			} catch {
				// Teardown can race lock release.
			}
		}
	})();
	await Promise.all([acceptBidi, acceptUni]);
	await Promise.all(tasks);
	if (taskErrors.length > 0) throw taskErrors[0];
}

export async function exerciseServerStreamProbe(
	session: ServerSession,
	payload: Uint8Array,
	onBidiOpened: () => void,
	onUniOpened: () => void,
): Promise<void> {
	const bidi = await session.createBidirectionalStream();
	onBidiOpened();
	await awaitWithTimeout(
		"server bidi probe",
		endWritableProbe(bidi, payload),
		5000,
	);
	bidi.destroy();

	const uni = await session.createUnidirectionalStream();
	onUniOpened();
	await awaitWithTimeout(
		"server uni probe",
		endWritableProbe(uni, payload),
		5000,
	);
	uni.destroy();
}

function normalizeObservedPeerIp(peerIp: string): string {
	const raw = peerIp.trim();
	const bracketed = raw.startsWith("[") && raw.endsWith("]");
	const ip = bracketed ? raw.slice(1, -1) : raw;
	const version = isIP(ip);
	if (version === 4 && !bracketed) return ip;
	if (version !== 6 || ip.includes("%")) return "";
	const canonical = new URL("http://[" + ip + "]/").hostname.slice(1, -1);
	if (!canonical.startsWith("::ffff:")) return canonical;
	const groups = expandIpv6(canonical);
	if (!groups || groups[5] !== 65535) return canonical;
	return groups
		.slice(6)
		.flatMap((word) => [word >>> 8, word & 255])
		.join(".");
}

function expandIpv6(ip: string): number[] | null {
	const [leftText, rightText] = ip.split("::", 2);
	if (ip.includes("::") && ip.indexOf("::") !== ip.lastIndexOf("::")) {
		return null;
	}
	const left = leftText ? leftText.split(":") : [];
	const right = rightText ? rightText.split(":") : [];
	const missing = 8 - left.length - right.length;
	if (missing < 0 || (!ip.includes("::") && missing !== 0)) return null;
	const groups = [
		...left,
		...Array.from({ length: missing }, () => "0"),
		...right,
	].map((group) => Number.parseInt(group, 16));
	return groups.length === 8 && groups.every((group) => Number.isFinite(group))
		? groups
		: null;
}

function observedPeerPrefix(peerIp: string): string {
	if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(peerIp)) {
		const octets = peerIp.split(".");
		return `${octets[0]}.${octets[1]}.${octets[2]}.0/24`;
	}
	if (peerIp === "::1") return "::1/128";
	const groups = expandIpv6(peerIp);
	if (!groups) return `${peerIp}/unknown`;
	return `${groups
		.slice(0, 4)
		.map((group) => group.toString(16))
		.join(":")}::/64`;
}

function isLoopbackPeer(peerIp: string): boolean {
	return peerIp === "::1" || peerIp.startsWith("127.");
}

export function buildSourceIdentityProof(
	serverObservedPeerIps: Iterable<string>,
): SourceIdentityProof {
	const identities = [
		...new Set(
			[...serverObservedPeerIps].map(normalizeObservedPeerIp).filter(Boolean),
		),
	].sort();
	const prefixes = [...new Set(identities.map(observedPeerPrefix))].sort();
	const environment =
		identities.length === 0
			? "none-observed"
			: identities.every(isLoopbackPeer)
				? "loopback-only"
				: "external-observed";
	return {
		kind: "server-observed-peer-ip",
		environment,
		identities,
		prefixes,
		sourceIdentityCount: identities.length,
		sourcePrefixCount: prefixes.length,
	};
}

export function evaluateSourceIdentityProof(
	proof: SourceIdentityProof,
	minimumIdentityCount: number,
): string[] {
	if (!Number.isSafeInteger(minimumIdentityCount) || minimumIdentityCount < 1)
		return ["invalid minimum source identity count"];
	if (
		!Array.isArray(proof.identities) ||
		!proof.identities.every((ip) => typeof ip === "string") ||
		!isDeepStrictEqual(proof, buildSourceIdentityProof(proof.identities))
	)
		return ["inconsistent server-observed source identity proof"];
	const failures: string[] = [];
	if (proof.sourceIdentityCount < minimumIdentityCount) {
		failures.push(
			`server-observed sourceIdentityCount ${proof.sourceIdentityCount} below required ${minimumIdentityCount}`,
		);
	}
	if (minimumIdentityCount > 1 && proof.environment === "loopback-only") {
		failures.push(
			`server observed ${proof.sourceIdentityCount} loopback-only peer identities; external source addresses are required to prove source diversity`,
		);
	}
	return failures;
}

export function recoveredToSteadyBaseline(
	baseline: FinalGauges,
	current: FinalGauges,
): boolean {
	// session_driver.rs starts two accept loops, two create loops and one
	// datagram loop. stream_accept.rs also charges each short-lived discard
	// to streamTasksActive. Only credit a decrease when the corresponding
	// streams have finished AND every persistent owner remains accounted for.
	const persistent = 5 * baseline.sessionsActive;
	const finished = baseline.streamTasksActive - current.streamTasksActive;
	const discarded =
		baseline.sessionsActive > 0 &&
		current.streamTasksActive === persistent &&
		finished > 0 &&
		finished <= baseline.streamsActive - current.streamsActive;
	return (
		Number.isSafeInteger(baseline.sessionsActive) &&
		baseline.sessionsActive >= 0 &&
		Number.isSafeInteger(baseline.streamTasksActive) &&
		Number.isSafeInteger(current.streamTasksActive) &&
		current.streamTasksActive >= persistent &&
		current.sessionsActive === baseline.sessionsActive &&
		current.sessionTasksActive === baseline.sessionTasksActive &&
		(current.streamTasksActive === baseline.streamTasksActive || discarded) &&
		current.handshakesInFlight === baseline.handshakesInFlight &&
		// Streams are transient work and may finish naturally while the rejected
		// admission attempts are being measured. A lower count is recovered; any
		// increase would indicate new live stream work and must still fail.
		current.streamsActive <= baseline.streamsActive &&
		current.queuedBytesGlobal <= baseline.queuedBytesGlobal
	);
}

// Register each drain at submission. Attaching reactions to 20,000 already
// settled promises at the evidence boundary expands JSC's microtask queue
// long after the tasks have released their session resources.
export class WorkloadDrains {
	#pending = 0;
	#sealed = false;
	#complete?: (result: true | null) => void;

	get sealed() {
		return this.#sealed;
	}

	// Producers still running when the final copy is taken may move their
	// counters again afterwards, so their late totals are labeled unknown.
	get pending(): number {
		return this.#pending;
	}

	readonly #finish = () => {
		this.#pending--;
		if (this.#pending === 0) this.#complete?.(true);
	};

	track(task: Promise<void>) {
		if (this.#sealed) throw new Error("workload drain registered after seal");
		this.#pending++;
		// Each caller records the actual error separately, including late failures.
		void task.then(this.#finish, this.#finish);
	}

	async sealAndWait(timeoutMs: number): Promise<true | null> {
		if (this.#sealed) throw new Error("workload drains already sealed");
		this.#sealed = true;
		if (this.#pending === 0) return true;
		let timer: ReturnType<typeof setTimeout> | undefined;
		try {
			return await new Promise<true | null>((resolve) => {
				this.#complete = resolve;
				timer = setTimeout(() => resolve(null), timeoutMs);
			});
		} finally {
			this.#complete = undefined;
			if (timer !== undefined) clearTimeout(timer);
		}
	}
}

export async function awaitWithTimeout<T>(
	label: string,
	promise: Promise<T>,
	timeoutMs: number,
): Promise<T> {
	let timeoutId: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<T>((_, reject) => {
				timeoutId = setTimeout(() => {
					reject(new Error(`${label} timed out after ${timeoutMs}ms`));
				}, timeoutMs);
			}),
		]);
	} finally {
		if (timeoutId) clearTimeout(timeoutId);
	}
}

async function nextBeforeDeadline<T>(
	promise: Promise<T>,
	deadlineMs: number,
): Promise<T | null> {
	const remainingMs = deadlineMs - Date.now();
	if (remainingMs <= 0) return null;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let settleTimeout: ((value: null) => void) | undefined;
	const timeout = new Promise<null>((resolve) => {
		settleTimeout = resolve;
		timer = setTimeout(() => resolve(null), remainingMs);
	});
	return Promise.race([promise, timeout]).finally(() => {
		if (timer !== undefined) clearTimeout(timer);
		// Resolve the losing timeout immediately. This removes its race reaction
		// instead of retaining one pending reaction per hot-loop item until the
		// original drain deadline.
		settleTimeout?.(null);
	});
}

async function drainReadableBeforeDeadline(
	readable: ReadableStream<Uint8Array>,
	deadlineMs: number,
): Promise<void> {
	const reader = readable.getReader();
	try {
		while (Date.now() < deadlineMs) {
			const result = await nextBeforeDeadline(reader.read(), deadlineMs);
			if (!result || result.done) break;
		}
	} finally {
		await Promise.race([reader.cancel(), Bun.sleep(100)]).catch(
			() => undefined,
		);
		try {
			reader.releaseLock();
		} catch {
			// A cancelled reader may already have released its lock.
		}
	}
}

// The load client can exit before the native batch discard reports its count.
// Tie the observation to one server, and never infer receipt from a client send.
export function warmupReceipt(timeoutMs = 5000) {
	const received = Promise.withResolvers<void>();
	return {
		record: () => received.resolve(),
		wait: () =>
			awaitWithTimeout(
				"RSS warmup server datagram receipt",
				received.promise,
				timeoutMs,
			),
	};
}

// Closing a batched iterator after one yield abandons the other items
// already removed from the native queue. Consume the entire probe batch.
export async function echoProbeAndDrain(
	session: ServerSession,
	deadlineMs: number,
	count: (n: number) => void,
	echoed: (prefetched: number) => void,
) {
	const probe = session as ServerSession & {
		__readDatagramProbeBatch(): Promise<Uint8Array[] | null>;
	};
	const batch = await nextBeforeDeadline(
		probe.__readDatagramProbeBatch(),
		deadlineMs,
	);
	if (!batch?.length) return;
	for (const [index, datagram] of batch.entries()) {
		count(1);
		if (index === 0)
			await awaitWithTimeout(
				"probe echo",
				session.sendDatagram(datagram),
				Math.max(1, deadlineMs - Date.now()),
			);
	}
	echoed(batch.length - 1);
	await drainSessionDatagramsBeforeDeadline(session, deadlineMs, count);
}

// EOF comes from native code. A watchdog firing is missing evidence, not EOF.
// The native timeout starts inside the operation and the count has no sampling
// timestamp, so an untimely reply cannot establish which side of the cutoff
// received the data. Keep its value diagnostic and never extend the window.
export async function bulkDiscardCount(
	kind: "datagram" | "bidi" | "uni",
	deadlineMs: number,
	discard: (timeoutMs: number) => Promise<number | null | undefined>,
) {
	const remainingMs = deadlineMs - Date.now();
	if (remainingMs <= 0)
		throw new Error(`${kind} discard deadline expired before start`);
	const pending = discard(remainingMs);
	const count = await awaitWithTimeout(
		`${kind} discard report`,
		pending,
		Math.max(0, deadlineMs - Date.now()),
	);
	if (Date.now() >= deadlineMs)
		throw new Error(
			`${kind} discard report reached deadline (uncredited=${count})`,
		);
	if (count === null) return 0;
	if (count === undefined || !Number.isSafeInteger(count) || count < 0)
		throw new Error(`invalid ${kind} discard count`);
	return count;
}

function warmupIdle(gauges: FinalGauges) {
	return (
		gauges.sessionsActive === 0 &&
		gauges.sessionTasksActive === 0 &&
		gauges.streamTasksActive === 0 &&
		gauges.handshakesInFlight === 0 &&
		gauges.streamsActive === 0 &&
		gauges.queuedBytesGlobal === 0
	);
}

export async function verifyWarmupDrains(
	gauges: FinalGauges,
	tasks: readonly Promise<void>[],
	deadlineMs: number,
) {
	const results = await awaitWithTimeout(
		"RSS warmup discard reports",
		Promise.allSettled(tasks),
		Math.max(0, deadlineMs - Date.now()),
	);
	for (const result of results)
		if (result.status === "rejected") throw result.reason;
	if (!warmupIdle(gauges)) throw Error("RSS warmup did not reach zero gauges");
}

async function drainSessionDatagramsBeforeDeadline(
	session: ServerSession,
	deadlineMs: number,
	onDatagram: (count: number) => void,
	requireNative = false,
): Promise<void> {
	const discardDatagrams = (
		session as ServerSession & {
			discardIncomingDatagrams?: (
				timeoutMs?: number,
			) => Promise<number | null | undefined>;
		}
	).discardIncomingDatagrams;
	if (discardDatagrams) {
		const result = await bulkDiscardCount("datagram", deadlineMs, (ms) =>
			discardDatagrams.call(session, ms),
		);
		if (result > 0) onDatagram(result);
		return;
	}

	const discardDatagram = (
		session as ServerSession & {
			discardIncomingDatagram?: (
				timeoutMs?: number,
			) => Promise<boolean | null | undefined>;
		}
	).discardIncomingDatagram;
	if (discardDatagram) {
		let fallbackToPayloadReader = false;
		while (Date.now() < deadlineMs) {
			const remainingMs = Math.max(1, deadlineMs - Date.now());
			const next = discardDatagram.call(session, remainingMs);
			const result = await nextBeforeDeadline(next, deadlineMs);
			if (result === undefined) {
				fallbackToPayloadReader = true;
				break;
			}
			if (result === null || result === undefined) return;
			if (result === false) continue;
			onDatagram(1);
		}
		if (!fallbackToPayloadReader) return;
	}

	if (requireNative) throw new Error("native discard unavailable");
	const iterator = session.incomingDatagrams()[Symbol.asyncIterator]();
	try {
		while (Date.now() < deadlineMs) {
			const next = iterator.next();
			const result = await nextBeforeDeadline(next, deadlineMs);
			if (!result || result.done) break;
			onDatagram(1);
		}
	} finally {
		await iterator.return?.();
	}
}

export async function drainSessionStreamsBeforeDeadline(
	session: ServerSession,
	deadlineMs: number,
	onStream: () => void,
): Promise<void> {
	const discardBidiStreams = (
		session as ServerSession & {
			discardIncomingBidiStreams?: (
				timeoutMs?: number,
			) => Promise<number | null | undefined>;
		}
	).discardIncomingBidiStreams;
	const discardUniStreams = (
		session as ServerSession & {
			discardIncomingUniStreams?: (
				timeoutMs?: number,
			) => Promise<number | null | undefined>;
		}
	).discardIncomingUniStreams;
	if (discardBidiStreams && discardUniStreams) {
		const results = await Promise.allSettled([
			bulkDiscardCount("bidi", deadlineMs, (ms) =>
				discardBidiStreams.call(session, ms),
			),
			bulkDiscardCount("uni", deadlineMs, (ms) =>
				discardUniStreams.call(session, ms),
			),
		]);
		const errors: string[] = [];
		for (const result of results) {
			if (result.status === "rejected") errors.push(String(result.reason));
			else for (let i = 0; i < result.value; i += 1) onStream();
		}
		if (errors.length) throw Error(errors.join(", "));
		return;
	}

	const drainIncoming = async (
		streams: ReadableStream<
			| {
					readable: ReadableStream<Uint8Array>;
					writable: WritableStream<Uint8Array>;
			  }
			| ReadableStream<Uint8Array>
		>,
	): Promise<void> => {
		const reader = streams.getReader();
		try {
			while (Date.now() < deadlineMs) {
				const result = await nextBeforeDeadline(reader.read(), deadlineMs);
				if (!result || result.done) break;
				onStream();
				const stream = result.value;
				const readable = "readable" in stream ? stream.readable : stream;
				await drainReadableBeforeDeadline(readable, deadlineMs);
				// A bidi readable can reach EOF while its writable half is still
				// open.  The native wrapper intentionally keeps that half alive for
				// allow-half-open semantics, so a drain-all harness must terminate it
				// explicitly or tens of thousands of completed stream wrappers can
				// accumulate until GC.  This is cleanup of the exercised workload,
				// not a relaxed RSS comparator.
				if ("readable" in stream) {
					await Promise.race([stream.writable.abort(), Bun.sleep(100)]).catch(
						() => undefined,
					);
				}
			}
		} finally {
			await Promise.race([reader.cancel(), Bun.sleep(100)]).catch(
				() => undefined,
			);
			try {
				reader.releaseLock();
			} catch {
				// A cancelled reader may already have released its lock.
			}
		}
	};

	await Promise.all([
		drainIncoming(session.incomingBidirectionalStreams),
		drainIncoming(session.incomingUnidirectionalStreams),
	]);
}

export function captureReadable(
	stream: NodeJS.ReadableStream & {
		on(event: "data", listener: (chunk: string | Buffer) => void): unknown;
		on(event: "end", listener: () => void): unknown;
		on(event: "error", listener: (error: Error) => void): unknown;
		removeListener(
			event: string,
			listener: (...args: unknown[]) => void,
		): unknown;
		destroy?: (error?: Error) => void;
	},
): StreamCaptureController {
	let text = "";
	let settled = false;
	let resolvePromise!: (value: { text: string; ended: boolean }) => void;
	const promise = new Promise<{ text: string; ended: boolean }>((resolve) => {
		resolvePromise = resolve;
	});
	const settle = (ended: boolean) => {
		if (settled) return;
		settled = true;
		stream.removeListener("data", onData);
		stream.removeListener("end", onEnd);
		stream.removeListener("error", onError);
		resolvePromise({ text, ended });
	};
	const onData = (chunk: string | Buffer) => {
		text += typeof chunk === "string" ? chunk : chunk.toString("utf8");
	};
	const onEnd = () => settle(true);
	const onError = () => settle(false);
	stream.on("data", onData);
	stream.on("end", onEnd);
	stream.on("error", onError);
	return {
		promise,
		abort: () => {
			try {
				stream.destroy?.();
			} catch {}
			settle(false);
		},
	};
}

export function windowsTreeSignal(pid: number, signal: "SIGTERM" | "SIGKILL") {
	const args = ["/pid", String(pid), "/t"];
	if (signal === "SIGKILL") args.push("/f");
	return { args, timeout: CHILD_TERMINATE_GRACE_MS };
}

function signalProcessGroup(
	pid: number,
	signal: "SIGTERM" | "SIGKILL",
): boolean {
	if (process.platform === "win32") {
		const { args, timeout } = windowsTreeSignal(pid, signal);
		const result = spawnSync("taskkill", args, {
			timeout,
			cwd: ROOT,
			stdio: "ignore",
		});
		return result.status === 0;
	}
	try {
		process.kill(-pid, signal);
		return true;
	} catch {
		return false;
	}
}

async function terminateProcessTree(
	pid: number,
	exitPromise: Promise<unknown>,
	terminateGraceMs: number,
): Promise<boolean> {
	if (pid <= 0) return false;
	// forceKilled records escalation, not OS confirmation. Only an observed
	// exit event supplies a termination signal.
	let forceKilled = false;
	signalProcessGroup(pid, "SIGTERM");
	const exitedAfterTerm =
		(await Promise.race([
			exitPromise.then(() => true),
			Bun.sleep(terminateGraceMs).then(() => false),
		])) === true;
	if (exitedAfterTerm) return false;
	signalProcessGroup(pid, "SIGKILL");
	forceKilled = true;
	await Promise.race([exitPromise, Bun.sleep(terminateGraceMs)]);
	return forceKilled;
}

async function reapPipeHolders(
	pid: number,
	terminateGraceMs: number,
): Promise<boolean> {
	if (pid <= 0) return false;
	signalProcessGroup(pid, "SIGTERM");
	await Bun.sleep(terminateGraceMs);
	signalProcessGroup(pid, "SIGKILL");
	return true;
}

export async function awaitCaptureWithinTimeout(
	controller: StreamCaptureController,
	drainTimeoutMs: number,
): Promise<{ text: string; ended: boolean; timedOut: boolean }> {
	// A losing sleep retains the controller and both the stream and its
	// unread buffer through the timer's Promise reaction until the deadline.
	let drainTimer: ReturnType<typeof setTimeout> | undefined;
	const outcome = await Promise.race([
		controller.promise.then((result) => ({
			...result,
			timedOut: false,
		})),
		new Promise<null>((resolve) => {
			drainTimer = setTimeout(() => resolve(null), drainTimeoutMs);
		}),
	]).finally(() => clearTimeout(drainTimer));
	if (outcome) {
		if (!outcome.ended) throw new Error("client output pipe failed before EOF");
		return outcome;
	}
	controller.abort();
	const aborted = await controller.promise;
	return {
		...aborted,
		timedOut: true,
	};
}

// Keep the last reap bounded even if the OS never delivers an exit event.
export function awaitTerminatedChild(
	exit: Promise<{ code: number | null; signal: string | null }>,
	graceMs: number,
) {
	return awaitWithTimeout("child.exited", exit, Math.max(graceMs, 1));
}

export function closeCampaignServer<T>(
	server: { close(): Promise<T> },
	timeoutMs = SERVER_CLOSE_TIMEOUT_MS,
) {
	return awaitWithTimeout("server.close", server.close(), timeoutMs);
}

export async function runCommandWithBoundedOutput(
	command: string[],
	options: BoundedCommandOptions = {},
): Promise<BoundedCommandResult> {
	const startedAt = performance.now();
	const child = spawn(command[0] ?? "", command.slice(1), {
		cwd: options.cwd ?? ROOT,
		env: { ...process.env, ...options.env },
		stdio: ["ignore", "pipe", "pipe"],
		detached: process.platform !== "win32",
	});
	const stdoutCapture = captureReadable(child.stdout);
	const stderrCapture = captureReadable(child.stderr);
	const exitPromise = new Promise<{
		code: number | null;
		signal: string | null;
	}>((resolve, reject) => {
		child.once("error", reject);
		child.once("exit", (code, signal) => {
			resolve({ code, signal });
		});
	});

	const outerTimeoutMs = options.outerTimeoutMs ?? CHILD_EXIT_TIMEOUT_MS;
	const terminateGraceMs = options.terminateGraceMs ?? CHILD_TERMINATE_GRACE_MS;
	const drainTimeoutMs = options.drainTimeoutMs ?? CHILD_DRAIN_TIMEOUT_MS;
	let timedOut = false;
	let forceKilled = false;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let exit = await Promise.race([
		exitPromise.then((value) => ({ kind: "exit" as const, value })),
		new Promise<{ kind: "timeout" }>((resolve) => {
			timer = setTimeout(() => resolve({ kind: "timeout" }), outerTimeoutMs);
		}),
	]).finally(() => clearTimeout(timer));
	if (exit.kind === "timeout") {
		timedOut = true;
		forceKilled = await terminateProcessTree(
			child.pid ?? 0,
			exitPromise,
			terminateGraceMs,
		);
		exit = {
			kind: "exit",
			value: await awaitTerminatedChild(exitPromise, terminateGraceMs).catch(
				() => ({ code: -1, signal: null }),
			),
		};
	}

	// Both readers are already consuming bytes. Settle both even when one
	// fails, then reap any surviving pipe holders before reporting the error.
	const [stdoutDrain, stderrDrain] = await Promise.allSettled([
		awaitCaptureWithinTimeout(stdoutCapture, drainTimeoutMs),
		awaitCaptureWithinTimeout(stderrCapture, drainTimeoutMs),
	]);
	if (stdoutDrain.status === "rejected" || stderrDrain.status === "rejected") {
		await reapPipeHolders(child.pid ?? 0, terminateGraceMs);
		if (stdoutDrain.status === "rejected") throw stdoutDrain.reason;
		if (stderrDrain.status === "rejected") throw stderrDrain.reason;
	}
	const stdoutResult = stdoutDrain.value;
	const stderrResult = stderrDrain.value;
	if (stdoutResult.timedOut || stderrResult.timedOut) {
		timedOut = true;
		forceKilled =
			(await reapPipeHolders(child.pid ?? 0, terminateGraceMs)) || forceKilled;
		// Abort already detached the readers. Preserve their original timeout
		// flags and partial diagnostics instead of treating abort as EOF.
	}

	return {
		stdout: stdoutResult.text,
		stderr: stderrResult.text,
		exitCode: exit.value.code ?? -1,
		exitSignal: exit.value.signal,
		timedOut,
		forceKilled,
		stdoutDrainTimedOut: stdoutResult.timedOut,
		stderrDrainTimedOut: stderrResult.timedOut,
		durationMs: Number((performance.now() - startedAt).toFixed(3)),
	};
}

export function validateScaleCampaignConfig(
	config: ScaleCampaignConfig,
): string[] {
	const failures: string[] = [];
	if (
		!Number.isInteger(config.basePort) ||
		config.basePort < 0 ||
		(config.basePort !== 0 && config.basePort + config.serverCount - 1 > 65535)
	) {
		failures.push("basePort must be zero or start a valid server port range");
	}
	const integerFields = [
		["sessions", config.sessions],
		["durationSec", config.durationSec],
		["serverCount", config.serverCount],
		["clientCount", config.clientCount],
		["minLiveSessions", config.minLiveSessions],
		["minLiveSetHoldMs", config.minLiveSetHoldMs],
		["minSourceIdentityCount", config.minSourceIdentityCount],
		["overloadSessionsPerServer", config.overloadSessionsPerServer],
		["overloadRecoveryTimeoutMs", config.overloadRecoveryTimeoutMs],
	] as const;
	for (const [name, value] of integerFields) {
		if (!Number.isFinite(value) || !Number.isInteger(value) || value <= 0) {
			failures.push(`${name} must be a finite integer greater than 0`);
		}
	}
	for (const [name, value] of [
		["datagramsPerSec", config.datagramsPerSec],
		["streamsPerSec", config.streamsPerSec],
	] as const) {
		if (!Number.isFinite(value) || !Number.isInteger(value) || value < 0) {
			failures.push(
				`${name} must be a finite integer greater than or equal to 0`,
			);
		}
	}
	if (config.datagramsPerSec === 0 && config.streamsPerSec === 0) {
		failures.push("datagramsPerSec or streamsPerSec must be greater than 0");
	}
	if (
		!(
			"probe" === config.workloadMode ||
			"drain-all" === config.workloadMode ||
			"single-reader" === config.workloadMode ||
			"unread-pressure" === config.workloadMode
		)
	) {
		failures.push(
			"workloadMode must be probe, drain-all, single-reader, or unread-pressure",
		);
	}
	const numberFields = [
		["minSuccessRate", config.minSuccessRate],
		["maxRssMb", config.maxRssMb],
		["maxRecoveryRssRatio", config.maxRecoveryRssRatio],
		["maxFairnessGap", config.maxFairnessGap],
		["p99HandshakeMs", config.p99HandshakeMs],
		["p99DatagramEnqueueMs", config.p99DatagramEnqueueMs],
		["p99StreamOpenMs", config.p99StreamOpenMs],
	] as const;
	for (const [name, value] of numberFields) {
		if (!Number.isFinite(value) || value <= 0) {
			failures.push(`${name} must be a finite number greater than 0`);
		}
	}
	if (
		!Number.isFinite(config.minDeliveryRatio) ||
		config.minDeliveryRatio <= 0 ||
		config.minDeliveryRatio > 1
	) {
		failures.push(
			"minDeliveryRatio must be a finite number greater than 0 and at most 1",
		);
	}
	const clientTargetHost =
		config.clientTargetHost?.trim() ?? DEFAULT_CLIENT_TARGET_HOST;
	if (!clientTargetHost) {
		failures.push("clientTargetHost must be a non-empty host name or IP");
	}
	const launches = normalizedClientLaunches(config);
	if (launches.length === 0) {
		failures.push("clientLaunches must contain at least one launch definition");
	}
	for (const launch of launches) {
		if (!launch.label.trim()) {
			failures.push("clientLaunches entries must have a non-empty label");
		}
		if (!Array.isArray(launch.commandPrefix)) {
			failures.push(
				`client launch ${launch.label} commandPrefix must be an array`,
			);
		}
	}
	return failures;
}

export function readerMetrics(
	port: string,
	c: ReaderCounts[string],
	clients: ClientSummary[],
	seconds: number,
) {
	const summaries = clients.filter((s) => String(s.serverPort) === port);
	const records = summaries.flatMap((s) =>
		(s.readerFinal ?? []).map((line) => ({ s, line })),
	);
	const record = records[0];
	const parts = record?.line.split(" ");
	const sent = Number(parts?.[2]);
	const [, client, session] = c.id?.split(":") ?? [];
	const total = summaries.reduce((n, s) => n + s.datagramsSent, 0);
	const planned = summaries.reduce(
		(n, s) => n + s.requestedSessions * c.expected,
		0,
	);
	const valid =
		records.length === 1 &&
		record &&
		parts?.length === 3 &&
		parts[0] === "reader-final" &&
		parts[1] === c.id &&
		parts[2] === String(sent) &&
		client === String(record.s.clientIndex) &&
		Number.isSafeInteger(Number(session)) &&
		Number(session) >= 0 &&
		Number(session) < record.s.requestedSessions &&
		Number.isSafeInteger(sent) &&
		sent > 0 &&
		sent <= c.expected &&
		sent <= record.s.datagramsSent &&
		Number.isSafeInteger(c.max) &&
		Number(c.max) >= 0 &&
		Number(c.max) < sent &&
		c.delivered <= sent &&
		c.discarded <= total - sent;
	return {
		valid: Boolean(valid),
		scheduled: planned,
		sent: total,
		offeredFraction: total / planned,
		achievedPerSec: total / seconds,
		readerScheduled: c.expected,
		readerSent: sent,
		readerOfferedFraction: sent / c.expected,
		readerPerSec: sent / seconds,
		readerDelivery: c.delivered / sent,
		discardDelivery: total === sent ? 1 : c.discarded / (total - sent),
	};
}

function measuredClientTraffic(
	summary: ClientSummary,
	workloadMode: ScaleWorkloadMode,
) {
	// The probe suite contributes one setup echo and four client streams per
	// successful session. Neither the echo nor stream setup establishes load.
	// Drain-only generators skip the suite and use the whole traffic count.
	return {
		clientIndex: summary.clientIndex,
		port: summary.serverPort,
		datagrams:
			workloadMode === "probe"
				? summary.datagramsSent - summary.okSessions
				: summary.datagramsSent,
		streams:
			summary.loadStreamsOpened ??
			(workloadMode === "probe" ? 0 : summary.streamsOpened),
	};
}

export function evaluateWorkloadEvidence(input: {
	datagramsPerSec: number;
	streamsPerSec: number;
	workloadMode?: ScaleWorkloadMode;
	minDeliveryRatio?: number;
	clientSummaries: ClientSummary[];
	serverDatagramSends: number;
	serverDatagramsReceived?: number;
	readerCounts?: ReaderCounts;
	serverDatagramsReceivedByPort?: Record<string, number>;
	serverBidiStreamsOpened: number;
	serverUniStreamsOpened: number;
	serverStreamsAccepted?: number;
	serverStreamsAcceptedByPort?: Record<string, number>;
	serverDatagramErrors: number;
	serverStreamErrors: number;
	p99HandshakeMs: number | null;
	p99DatagramEnqueueMs: number | null;
	p99StreamOpenMs: number | null;
}): string[] {
	const failures: string[] = [];
	const workloadMode = input.workloadMode ?? "probe";
	if (workloadMode === "unread-pressure")
		failures.push("unread-pressure is diagnostic only");
	const draining =
		workloadMode === "single-reader" || workloadMode === "drain-all";
	function reconcile(
		label: string,
		expected: Record<string, number>,
		actual: Record<string, number> = {},
		total: number,
	) {
		if (
			Object.keys(actual).some((port) => !Object.hasOwn(expected, port)) ||
			Object.entries(expected).some(
				([port, n]) =>
					!Number.isSafeInteger(n) ||
					n <= 0 ||
					!Number.isSafeInteger(actual[port]) ||
					(actual[port] ?? -1) < 0 ||
					(actual[port] ?? -1) > n,
			) ||
			!Number.isSafeInteger(total) ||
			Object.values(actual).reduce((a, b) => a + b, 0) !== total
		)
			failures.push(`invalid ${label} accounting`);
	}

	const minDeliveryRatio = input.minDeliveryRatio ?? 0.95;
	const incomplete = input.clientSummaries.some(
		(client) => client.evidenceError,
	);
	if (incomplete)
		failures.push("client traffic unknown: incomplete primary evidence");
	const measured = input.clientSummaries.map((summary) =>
		measuredClientTraffic(summary, workloadMode),
	);
	const totalDatagrams = measured.reduce(
		(sum, item) => sum + item.datagrams,
		0,
	);
	const totalStreams = measured.reduce((sum, item) => sum + item.streams, 0);
	if (!incomplete && workloadMode === "probe") {
		for (const { port, datagrams, streams } of measured) {
			if (
				input.datagramsPerSec > 0 &&
				totalDatagrams > 0 &&
				(!Number.isSafeInteger(datagrams) || datagrams <= 0)
			)
				failures.push(
					`load-client on port ${port} has no measured datagrams after setup`,
				);
			if (
				input.streamsPerSec > 0 &&
				totalStreams > 0 &&
				(!Number.isSafeInteger(streams) || streams <= 0)
			)
				failures.push(
					`load-client on port ${port} has no measured streams after setup`,
				);
		}
	}
	for (const [name, value, required] of [
		["handshake", input.p99HandshakeMs, true],
		["datagram enqueue", input.p99DatagramEnqueueMs, input.datagramsPerSec > 0],
		["stream open", input.p99StreamOpenMs, input.streamsPerSec > 0],
	] as const) {
		if (value == null) {
			if (required) failures.push(`missing ${name} p99 evidence`);
		} else if (!Number.isFinite(value) || value < 0) {
			failures.push(`invalid ${name} p99 evidence`);
		}
	}
	if (
		input.datagramsPerSec > 0 &&
		!incomplete &&
		(!Number.isSafeInteger(totalDatagrams) || totalDatagrams <= 0)
	) {
		failures.push(
			"workload did not send any datagrams despite a positive datagram rate target",
		);
	}
	if (input.datagramsPerSec > 0 && input.serverDatagramSends <= 0) {
		failures.push(
			"server workload did not send any datagrams despite a positive datagram rate target",
		);
	}
	// Probe mode also drains incoming traffic. One setup echo per session
	// appears on both sides and cannot contribute to measured delivery.
	const probeDelivery =
		workloadMode === "probe" && !incomplete && totalDatagrams > 0;
	if ((draining || probeDelivery) && input.datagramsPerSec > 0) {
		const expectedByPort: Record<string, number> = {};
		const setupByPort: Record<string, number> = {};
		let setupCount = 0;
		for (const client of input.clientSummaries) {
			const port = String(client.serverPort);
			const setup = probeDelivery ? client.okSessions : 0;
			setupCount += setup;
			setupByPort[port] = (setupByPort[port] ?? 0) + setup;
			expectedByPort[port] = (expectedByPort[port] ?? 0) + client.datagramsSent;
		}
		const received = input.serverDatagramsReceived ?? 0;
		reconcile(
			"datagram",
			expectedByPort,
			input.serverDatagramsReceivedByPort,
			received,
		);
		if (probeDelivery && input.serverDatagramSends !== setupCount)
			failures.push("probe echo count disagrees with accepted sessions");
		const ratio = (received - setupCount) / Math.max(totalDatagrams, 1);
		if (ratio < minDeliveryRatio) {
			failures.push(
				`server datagram delivery ratio ${ratio.toFixed(4)} fell below ${minDeliveryRatio.toFixed(4)}`,
			);
		}
		if (workloadMode === "single-reader") {
			const counts = input.readerCounts ?? {};
			if (Object.keys(counts).some((p) => !Object.hasOwn(expectedByPort, p)))
				failures.push("unexpected reader port");
			for (const port of Object.keys(expectedByPort)) {
				const c = counts[port];
				if (c) {
					const m = readerMetrics(
						port,
						c,
						input.clientSummaries,
						c.expected / input.datagramsPerSec,
					);
					if (
						!m.valid ||
						m.readerDelivery < minDeliveryRatio ||
						m.discardDelivery < minDeliveryRatio
					)
						failures.push(
							`invalid reader send evidence or loss on port ${port}`,
						);
					if (
						m.offeredFraction < minDeliveryRatio ||
						m.readerOfferedFraction < minDeliveryRatio
					)
						failures.push(`scheduled workload shortfall on port ${port}`);
				}
				if (
					!c ||
					![c.expected, c.delivered, c.discarded].every(
						(n) => Number.isSafeInteger(n) && n >= 0,
					) ||
					c.expected <= 0 ||
					c.delivered / c.expected < minDeliveryRatio ||
					c.delivered + c.discarded !==
						input.serverDatagramsReceivedByPort?.[port]
				)
					failures.push(`invalid single-reader delivery on port ${port}`);
			}
		}
		for (const [port, expected] of Object.entries(expectedByPort)) {
			if (expected <= 0) continue;
			const actual = input.serverDatagramsReceivedByPort?.[port] ?? 0;
			const setup = setupByPort[port] ?? 0;
			if (actual < setup)
				failures.push(`missing setup receipts on port ${port}`);
			if (expected <= setup) continue;
			const perServerRatio = (actual - setup) / (expected - setup);
			if (perServerRatio < minDeliveryRatio) {
				failures.push(
					`server datagram delivery ratio for port ${port} ${perServerRatio.toFixed(4)} fell below ${minDeliveryRatio.toFixed(4)}`,
				);
			}
		}
	}
	if (
		input.streamsPerSec > 0 &&
		!incomplete &&
		(!Number.isSafeInteger(totalStreams) || totalStreams <= 0)
	) {
		failures.push(
			"workload did not open any streams despite a positive stream rate target",
		);
	}
	if (input.streamsPerSec > 0 && input.serverBidiStreamsOpened <= 0) {
		failures.push(
			"server workload did not open any bidirectional streams despite a positive stream rate target",
		);
	}
	if (input.streamsPerSec > 0 && input.serverUniStreamsOpened <= 0) {
		failures.push(
			"server workload did not open any unidirectional streams despite a positive stream rate target",
		);
	}
	if (draining && input.streamsPerSec > 0) {
		const accepted = input.serverStreamsAccepted ?? 0;
		const ratio = accepted / Math.max(totalStreams, 1);
		if (ratio < minDeliveryRatio) {
			failures.push(
				`server stream delivery ratio ${ratio.toFixed(4)} fell below ${minDeliveryRatio.toFixed(4)}`,
			);
		}
		const expectedByPort = input.clientSummaries.reduce<Record<string, number>>(
			(counts, summary) => {
				const port = String(summary.serverPort);
				counts[port] =
					(counts[port] ?? 0) +
					(summary.loadStreamsOpened ?? summary.streamsOpened);
				return counts;
			},
			{},
		);
		reconcile(
			"stream",
			expectedByPort,
			input.serverStreamsAcceptedByPort,
			accepted,
		);
		for (const [port, expected] of Object.entries(expectedByPort)) {
			if (expected <= 0) continue;
			const actual = input.serverStreamsAcceptedByPort?.[port] ?? 0;
			const perServerRatio = actual / expected;
			if (perServerRatio < minDeliveryRatio) {
				failures.push(
					`server stream delivery ratio for port ${port} ${perServerRatio.toFixed(4)} fell below ${minDeliveryRatio.toFixed(4)}`,
				);
			}
		}
	}
	if (input.serverDatagramErrors > 0) {
		failures.push(
			`server workload observed ${input.serverDatagramErrors} datagram exercise errors`,
		);
	}
	if (input.serverStreamErrors > 0) {
		failures.push(
			`server workload observed ${input.serverStreamErrors} stream exercise errors`,
		);
	}
	return failures;
}

// Synchronous deep copy taken immediately after the drain seal. Every
// counter container holds only primitives, so copying each nested reader
// record and per-port map fully isolates the frozen totals from late
// producers without introducing any wait.
export function snapshotWorkloadEvidence(
	live: WorkloadEvidenceSnapshot,
): WorkloadEvidenceSnapshot {
	const readerCounts: ReaderCounts = {};
	for (const [port, counts] of Object.entries(live.readerCounts)) {
		readerCounts[port] = { ...counts };
	}
	return {
		probeBatchTail: live.probeBatchTail,
		serverDatagramSends: live.serverDatagramSends,
		serverDatagramsReceived: live.serverDatagramsReceived,
		readerCounts,
		serverDatagramsReceivedByPort: { ...live.serverDatagramsReceivedByPort },
		serverBidiStreamsOpened: live.serverBidiStreamsOpened,
		serverUniStreamsOpened: live.serverUniStreamsOpened,
		serverStreamsAccepted: live.serverStreamsAccepted,
		serverStreamsAcceptedByPort: { ...live.serverStreamsAcceptedByPort },
		serverDatagramErrors: live.serverDatagramErrors,
		serverStreamErrors: live.serverStreamErrors,
	};
}

// Deltas over the union of keys so ports or reader records that first appear
// after the freeze are still visible at report time.
export function diffWorkloadEvidence(
	frozen: WorkloadEvidenceSnapshot,
	final: WorkloadEvidenceSnapshot,
): WorkloadEvidenceDelta {
	const scalars: Record<string, number> = {};
	for (const key of [
		"probeBatchTail",
		"serverDatagramSends",
		"serverDatagramsReceived",
		"serverBidiStreamsOpened",
		"serverUniStreamsOpened",
		"serverStreamsAccepted",
		"serverDatagramErrors",
		"serverStreamErrors",
	] as const) {
		const delta = final[key] - frozen[key];
		if (delta !== 0) scalars[key] = delta;
	}
	const mapDelta = (
		frozenMap: Record<string, number>,
		finalMap: Record<string, number>,
	) => {
		const out: Record<string, number> = {};
		for (const port of new Set([
			...Object.keys(frozenMap),
			...Object.keys(finalMap),
		])) {
			const delta = (finalMap[port] ?? 0) - (frozenMap[port] ?? 0);
			if (delta !== 0) out[port] = delta;
		}
		return out;
	};
	const readerRecords: Record<string, Record<string, number | string>> = {};
	for (const port of new Set([
		...Object.keys(frozen.readerCounts),
		...Object.keys(final.readerCounts),
	])) {
		const before = frozen.readerCounts[port];
		const after = final.readerCounts[port];
		if (!before || !after) {
			readerRecords[port] = { record: before ? "removed" : "late" };
			continue;
		}
		const fields: Record<string, number | string> = {};
		for (const field of ["expected", "delivered", "discarded"] as const) {
			const delta = after[field] - before[field];
			if (delta !== 0) fields[field] = delta;
		}
		if ((after.max ?? null) !== (before.max ?? null)) {
			fields.max = `${before.max ?? "unset"}->${after.max ?? "unset"}`;
		}
		if ((before.id ?? null) !== (after.id ?? null)) {
			fields.id =
				before.id === undefined
					? "late"
					: after.id === undefined
						? "removed"
						: "changed";
		}
		if (Object.keys(fields).length > 0) readerRecords[port] = fields;
	}
	return {
		scalars,
		receivedByPort: mapDelta(
			frozen.serverDatagramsReceivedByPort,
			final.serverDatagramsReceivedByPort,
		),
		acceptedByPort: mapDelta(
			frozen.serverStreamsAcceptedByPort,
			final.serverStreamsAcceptedByPort,
		),
		readerRecords,
	};
}

// Report-time assessment: the final copy is independent of the frozen one and
// any movement is a failure only — credit was already graded from the frozen
// totals, so late activity can never improve it. Producers still outstanding
// when the final copy is taken are labeled unknown.
export function lateWorkloadAssessment(
	frozen: WorkloadEvidenceSnapshot,
	final: WorkloadEvidenceSnapshot,
	outstandingProducers: number,
): { report: LateWorkloadReport; failures: string[] } {
	const delta = diffWorkloadEvidence(frozen, final);
	const lateActivity =
		Object.keys(delta.scalars).length > 0 ||
		Object.keys(delta.receivedByPort).length > 0 ||
		Object.keys(delta.acceptedByPort).length > 0 ||
		Object.keys(delta.readerRecords).length > 0;
	const failures: string[] = [];
	if (lateActivity) {
		failures.push(
			`workload producers emitted late activity after the evidence freeze: ${JSON.stringify(delta)}; late activity never improves credit (credit totals stay frozen)`,
		);
	}
	return {
		report: {
			final,
			delta,
			outstandingProducers,
			producerStatus: outstandingProducers > 0 ? "unknown" : "settled",
			lateActivity,
		},
		failures,
	};
}

// The artifact publishes exactly the frozen workload totals (same object the
// evaluator graded), so failure messages and the serialized summary can never
// cite different counts for the same quantity.
export function workloadArtifactFields(
	frozen: WorkloadEvidenceSnapshot,
	workloadMode: ScaleWorkloadMode,
) {
	return {
		probeBatchTail: frozen.probeBatchTail,
		serverDatagramSends: frozen.serverDatagramSends,
		serverDatagramsReceived: frozen.serverDatagramsReceived,
		serverDatagramsReceivedByPort: frozen.serverDatagramsReceivedByPort,
		...(workloadMode === "single-reader"
			? { readerCounts: frozen.readerCounts }
			: {}),
		serverBidiStreamsOpened: frozen.serverBidiStreamsOpened,
		serverUniStreamsOpened: frozen.serverUniStreamsOpened,
		serverStreamsAccepted: frozen.serverStreamsAccepted,
		serverStreamsAcceptedByPort: frozen.serverStreamsAcceptedByPort,
		serverDatagramErrors: frozen.serverDatagramErrors,
		serverStreamErrors: frozen.serverStreamErrors,
	};
}

export function evaluateOverloadEvidence(evidence: OverloadEvidence): string[] {
	const failures: string[] = [];
	if (evidence.rejectedSessions <= 0) {
		failures.push("overload phase did not reject any admission");
	}
	if (evidence.acceptedSessions > 0) {
		failures.push("overload phase admitted sessions beyond the configured cap");
	}
	if (
		evidence.admissionShedCount <= 0 ||
		evidence.limitExceededDelta + evidence.rateLimitedDelta <= 0
	) {
		failures.push(
			"overload phase produced no limit/rate admission-shed evidence",
		);
	}
	if (evidence.attemptedSessions > 0 && evidence.admissionShedCount === 0) {
		failures.push(
			`overload phase attempted ${evidence.attemptedSessions} sessions but shed none; quiescence alone is not shed-and-recover evidence`,
		);
	}
	if (
		evidence.recoveredGauges !== null &&
		!recoveredToSteadyBaseline(
			evidence.steadyStateBeforeOverload,
			evidence.recoveredGauges,
		)
	) {
		failures.push("overload phase reported an inconsistent recovered sample");
	}
	if (evidence.recoveredGauges === null) {
		failures.push(
			"overload phase recorded no gauge sample that met the steady-state baseline",
		);
	}
	if (
		!recoveredToSteadyBaseline(
			evidence.steadyStateBeforeOverload,
			evidence.postOverloadGauges,
		)
	) {
		failures.push(
			"overload phase did not recover to its steady-state gauge baseline",
		);
	}
	return failures;
}

function rustcVersion() {
	let releaseToolchain: string | null = null;
	try {
		const releasePolicy = JSON.parse(
			readFileSync(resolve(ROOT, ".github/release-toolchain.json"), "utf8"),
		) as { rust?: unknown };
		releaseToolchain = Array.isArray(releasePolicy.rust)
			? String(releasePolicy.rust[0] ?? "").trim() || null
			: null;
	} catch {
		// Fall back to the host compiler when the release policy is unavailable.
	}
	const commands: string[][] = releaseToolchain
		? [
				["rustup", "run", releaseToolchain, "rustc", "-V"],
				["rustc", "-V"],
			]
		: [["rustc", "-V"]];
	for (const [command, ...args] of commands) {
		if (!command) continue;
		const result = spawnSync(command, args, { cwd: ROOT, encoding: "utf8" });
		if (result.status === 0) return result.stdout.trim();
	}
	return null;
}

function sourceMetadata() {
	const gitValue = (args: string[]) => {
		const result = spawnSync("git", args, {
			cwd: ROOT,
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		});
		return result.status === 0 ? result.stdout.trim() : null;
	};
	return {
		sha: gitValue(["rev-parse", "HEAD"]),
		...(process.env.LOAD_SCALE_H7_EVIDENCE === "1" || residencyAudit()
			? { dirty: gitValue(["status", "--porcelain"]) !== "" }
			: {}),
		branch: gitValue(["branch", "--show-current"]),
		commandLine: process.argv.join(" "),
	};
}

function getRssMb() {
	return process.memoryUsage().rss / (1024 * 1024);
}

/**
 * Physical footprint (macOS): the memory the OS actually charges the process
 * (ledger/jetsam metric). `resident_size` additionally counts MADV_FREE'd
 * reusable pages and clean shared library pages the OS can reclaim at any
 * moment, so it overstates process cost after page-in-heavy load. Returns
 * null off-macOS or if the syscall is unavailable.
 */
export const readPhysFootprintMb: (
	capture?: (raw: LinuxRollup) => void,
) => number | null = (() => {
	if (process.platform === "linux") {
		// Linux charged analog: Rss minus LazyFree (MADV_FREE'd pages stay in
		// Rss until reclaim but are not charged; smaps_rollup reports them).
		return (capture?: (raw: LinuxRollup) => void) => {
			try {
				const rollup = readFileSync("/proc/self/smaps_rollup", "utf8");
				if (capture) {
					const raw = parseRollup(rollup, Date.now());
					if (raw) capture(raw);
				}
				const field = (name: string): number | null => {
					const match = rollup.match(new RegExp(`^${name}:\\s+(\\d+) kB`, "m"));
					return match?.[1] != null ? Number(match[1]) : null;
				};
				const rssKb = field("Rss");
				if (rssKb == null) return null;
				const lazyFreeKb = field("LazyFree") ?? 0;
				return Number(((rssKb - lazyFreeKb) / 1024).toFixed(3));
			} catch {
				return null;
			}
		};
	}
	if (process.platform !== "darwin") return () => null;
	try {
		const { dlopen, FFIType, ptr } =
			require("bun:ffi") as typeof import("bun:ffi");
		const lib = dlopen("libproc.dylib", {
			proc_pid_rusage: {
				args: [FFIType.i32, FFIType.i32, FFIType.ptr],
				returns: FFIType.i32,
			},
		});
		const buf = new BigUint64Array(64);
		const RUSAGE_INFO_V4 = 4;
		// rusage_info_v4 layout: ri_uuid[16] then u64 fields;
		// ri_phys_footprint is at byte offset 72 (u64 index 9).
		return () => {
			buf.fill(0n);
			const rc = lib.symbols.proc_pid_rusage(
				process.pid,
				RUSAGE_INFO_V4,
				ptr(buf),
			);
			if (rc !== 0) return null;
			return Number((Number(buf[9]) / (1024 * 1024)).toFixed(3));
		};
	} catch {
		return () => null;
	}
})();

function residencyAudit() {
	return process.env.LOAD_SCALE_RESIDENCY_AUDIT === "1";
}

function getMemorySample(comparator = false): MemorySample {
	const memory = process.memoryUsage();
	const toMb = (bytes: number) => Number((bytes / (1024 * 1024)).toFixed(3));
	const sample: MemorySample = {
		rssMb: toMb(memory.rss),
		heapUsedMb: toMb(memory.heapUsed),
		externalMb: toMb(memory.external),
		arrayBuffersMb: toMb(memory.arrayBuffers),
	};
	sample.physFootprintMb = readPhysFootprintMb(
		comparator && residencyAudit()
			? (raw) => {
					sample.linuxRollup = raw;
				}
			: undefined,
	);
	return sample;
}

/**
 * Symmetric comparator sampling: every comparator sample (cold-start,
 * service-ready, pre-close, post-close) runs the identical purge + GC settle
 * and takes the median of three readings by charged memory, so the recovery
 * ratio compares like with like and no side of it is selectively purged.
 * Peak sampling never uses this — the high-water mark must stay raw.
 */
async function sampleComparatorMemory(): Promise<MemorySample> {
	releaseNativeMemory();
	if (typeof Bun.gc === "function") Bun.gc(true);
	await Bun.sleep(200);
	const samples: MemorySample[] = [];
	for (let i = 0; i < 3; i++) {
		if (i > 0) await Bun.sleep(100);
		samples.push(getMemorySample(true));
	}
	requireConsistentCharge(samples);
	samples.sort((a, b) => chargedMb(a) - chargedMb(b));
	return samples[1] as MemorySample;
}

export function nativeTransportPolicySnapshot() {
	return {
		revision:
			process.env.LOAD_SCALE_TRANSPORT_POLICY_REVISION?.trim() ||
			"native-h1a-flow-control-h1b-datagram-rx256k-tx64k",
		streamReceiveWindowBytes: DEFAULT_LIMITS.maxQueuedBytesPerStream,
		receiveWindowBytes: DEFAULT_LIMITS.maxQueuedBytesPerSession,
		sendWindowBytes: DEFAULT_LIMITS.maxQueuedBytesPerSession,
		datagramReceiveBufferBytes: 256 * 1024,
		datagramSendBufferBytes: 64 * 1024,
		datagramChannelCapacity: 2048,
		datagramChannelPolicy: "fixed-h2-candidate-disproved",
		maxDatagramSizeBytes: DEFAULT_LIMITS.maxDatagramSize,
	};
}

function processIsolatedRssTelemetry(): unknown {
	const raw = process.env.LOAD_SCALE_PROCESS_ISOLATED_RSS_JSON?.trim();
	if (!raw) return null;
	try {
		return JSON.parse(raw);
	} catch {
		return { invalidJson: true, raw };
	}
}

function aggregateGauges(snapshots: MetricsSnapshot[]): FinalGauges {
	return snapshots.reduce<FinalGauges>(
		(sum, snapshot) => ({
			sessionsActive: sum.sessionsActive + snapshot.sessionsActive,
			sessionTasksActive: sum.sessionTasksActive + snapshot.sessionTasksActive,
			streamTasksActive: sum.streamTasksActive + snapshot.streamTasksActive,
			handshakesInFlight: sum.handshakesInFlight + snapshot.handshakesInFlight,
			streamsActive: sum.streamsActive + snapshot.streamsActive,
			queuedBytesGlobal: sum.queuedBytesGlobal + snapshot.queuedBytesGlobal,
			rateLimitedCount: sum.rateLimitedCount + snapshot.rateLimitedCount,
			limitExceededCount: sum.limitExceededCount + snapshot.limitExceededCount,
		}),
		{
			sessionsActive: 0,
			sessionTasksActive: 0,
			streamTasksActive: 0,
			handshakesInFlight: 0,
			streamsActive: 0,
			queuedBytesGlobal: 0,
			rateLimitedCount: 0,
			limitExceededCount: 0,
		},
	);
}

export function parseLoadClientOutput(
	result: BoundedCommandResult,
	clientIndex: number,
	serverPort: number,
	requestedSessions: number,
): ClientSummary {
	const stdout = result.stdout;
	const readerFinal = stdout
		.split(/\r?\n/)
		.filter((line) => line.startsWith("reader-final"));
	const stderr = result.stderr;
	const sessions = stdout.match(/sessions ok=(\d+) err=(\d+)/);
	const clock = stdout.match(
		/clock expired=(\d+) late=(\d+) maxLagNs=(\d+)(?: maxSubmitNs=(\d+))?/,
	);
	const skipped = stdout.match(/skipped ticks=(\d+)/);
	const datagrams = stdout.match(/datagrams sent=(\d+) err=(\d+)/);
	const streams = stdout.match(/streams opened=(\d+) err=(\d+)/);
	const okSessions = sessions ? Number(sessions[1]) : 0;
	// Absent output is incomplete evidence, never a successful refusal.
	const sessionErrors = sessions ? Number(sessions[2]) : 0;
	const datagramsSent = datagrams ? Number(datagrams[1]) : 0;
	const datagramErrors = datagrams ? Number(datagrams[2]) : 0;
	const streamsOpened = streams ? Number(streams[1]) : 0;
	const loadStreams = stdout.match(/load streams opened=(\d+)/);
	const streamErrors = streams ? Number(streams[2]) : 0;
	return {
		clientIndex,
		stdout,
		...(readerFinal.length ? { readerFinal } : {}),
		serverPort,
		requestedSessions,
		okSessions,
		sessionErrors,
		datagramsSent,
		...(clock
			? {
					expiredTicks: Number(clock[1]),
					lateSends: Number(clock[2]),
					maxScheduleLagNs: Number(clock[3]),
					maxSubmissionNs: clock[4] ? Number(clock[4]) : undefined,
				}
			: {}),
		skippedTicks: skipped ? Number(skipped[1]) : undefined,
		datagramErrors,
		streamsOpened,
		loadStreamsOpened: loadStreams ? Number(loadStreams[1]) : undefined,
		streamErrors,
		successRate: requestedSessions === 0 ? 0 : okSessions / requestedSessions,
		exitCode: result.exitCode,
		exitSignal: result.exitSignal,
		timedOut: result.timedOut,
		forceKilled: result.forceKilled,
		stdoutDrainTimedOut: result.stdoutDrainTimedOut,
		stderrDrainTimedOut: result.stderrDrainTimedOut,
		durationMs: result.durationMs,
		stderr,
	};
}

async function ensureClientBinary(release: boolean) {
	let clientBin = CLIENT_BIN_RELEASE;
	if (!release && !existsSync(clientBin) && existsSync(CLIENT_BIN_DEBUG)) {
		clientBin = CLIENT_BIN_DEBUG;
	}
	if (existsSync(clientBin) && (!release || CLIENT_BIN_OVERRIDE)) {
		return clientBin;
	}
	// Rebuild the scale generator incrementally so an old binary cannot silently ignore --ramp-ms.
	const command = ["cargo", "build", "-p", "reference", "--bin", "load-client"];
	if (release) command.push("--release", "--locked");
	const proc = Bun.spawn(command, {
		cwd: ROOT,
		stdout: "pipe",
		stderr: "pipe",
		env: { ...process.env, CARGO_TARGET_DIR: `${ROOT}/target` },
	});
	const [stdout, stderr, exitCode] = await Promise.all([
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
		proc.exited,
	]);
	if (exitCode !== 0) {
		throw new Error(
			`${command.join(" ")} exited ${exitCode}\n${stdout}\n${stderr}`,
		);
	}
	const built = release ? CLIENT_BIN_RELEASE : CLIENT_BIN_DEBUG;
	if (!existsSync(built))
		throw new Error(
			`load-client build reported success but ${built} is missing`,
		);
	return built;
}

type ClientPlan = {
	clientIndex: number;
	serverIndex: number;
	serverPort: number;
	requestedSessions: number;
	launch: ClientLaunchConfig;
};

// A connected generator can still miss most of its schedule. Keep the
// admission result independent from the traffic produced after the ramp.
export function rampWorkloadFailures(
	config: ScaleCampaignConfig,
	client: ClientSummary,
): string[] {
	const failures: string[] = [];
	if (client.evidenceError)
		return [
			`load-client ${client.clientIndex} offered traffic unknown after ramp: incomplete evidence`,
		];
	const seconds = client.requestedSessions * config.durationSec;
	// Exactly one datagram echo probe per accepted session precedes the load.
	const loadDatagrams = client.datagramsSent - client.okSessions;
	for (const [label, actual, rate] of [
		["datagrams", loadDatagrams, config.datagramsPerSec],
		["streams", client.loadStreamsOpened, config.streamsPerSec],
	] as const) {
		const expected = seconds * rate;
		if (
			expected > 0 &&
			(actual === undefined ||
				!Number.isSafeInteger(actual) ||
				actual < Math.ceil(expected * config.minDeliveryRatio))
		) {
			failures.push(
				`load-client ${client.clientIndex} offered ${actual ?? "unknown"} of ${expected} scheduled ${label} after ramp`,
			);
		}
	}
	return failures;
}

export function scaleGeneratorCount(
	sessions: number,
	launches: number,
	explicit?: string,
): number {
	// A single generator serially spaces connection attempts by 10 ms.
	return explicit === undefined
		? Math.max(launches, sessions >= 10000 ? 10 : 1)
		: Number(explicit);
}

export function buildMainClientPlans(
	config: ScaleCampaignConfig,
): Omit<ClientPlan, "serverPort">[] {
	const launches = normalizedClientLaunches(config);
	const baseSessions = Math.floor(config.sessions / config.clientCount);
	const remainder = config.sessions % config.clientCount;
	return Array.from({ length: config.clientCount }, (_, clientIndex) => ({
		clientIndex,
		serverIndex: clientIndex % config.serverCount,
		requestedSessions: baseSessions + (clientIndex < remainder ? 1 : 0),
		launch: launches[clientIndex % launches.length] ?? {
			label: `client-${clientIndex}`,
			commandPrefix: [],
		},
	})).filter((plan) => plan.requestedSessions > 0);
}

async function runLoadClient(
	clientBin: string,
	plan: ClientPlan,
	options: {
		rampMs?: number;
		durationSec: number;
		datagramsPerSec: number;
		datagramGroup?: number;
		streamsPerSec: number;
		maxSessionErrors: number;
		maxStreamErrors?: number;
		skipProbes?: boolean;
		readerRun?: string;
	},
): Promise<ClientSummary> {
	const targetHost = plan.launch.urlHost?.trim() || DEFAULT_CLIENT_TARGET_HOST;
	const command = [
		...plan.launch.commandPrefix,
		clientBin,
		"--url",
		`https://${targetHost}:${plan.serverPort}`,
		"--sessions",
		String(plan.requestedSessions),
		"--duration",
		String(options.durationSec),
		...(options.rampMs ? ["--ramp-ms", String(options.rampMs)] : []),
		"--datagrams-per-sec",
		String(options.datagramsPerSec),
		...(options.datagramGroup
			? ["--datagram-group", String(options.datagramGroup)]
			: []),
		"--streams-per-sec",
		String(options.streamsPerSec),
		"--max-session-errors",
		String(options.maxSessionErrors),
		"--max-datagram-errors",
		"0",
		"--max-stream-errors",
		String(options.maxStreamErrors ?? 0),
		...(options.skipProbes ? ["--skip-probes"] : []),
	];
	const result = await runCommandWithBoundedOutput(command, {
		cwd: ROOT,
		env: {
			RUST_BACKTRACE: "1",
			LOAD_READER_TOKEN: options.readerRun
				? `${options.readerRun}:${plan.clientIndex}`
				: "",
		},
		outerTimeoutMs: Math.max(
			CHILD_EXIT_TIMEOUT_MS,
			(options.durationSec + 1) * 1_000 + CHILD_EXIT_TIMEOUT_MS,
		),
		terminateGraceMs: CHILD_TERMINATE_GRACE_MS,
		drainTimeoutMs: CHILD_DRAIN_TIMEOUT_MS,
	});
	const summary = parseLoadClientOutput(
		result,
		plan.clientIndex,
		plan.serverPort,
		plan.requestedSessions,
	);
	// Excess clients are graded against their exact denial transcript and
	// server deltas in runOverloadPhase. Retain all other failed transcripts
	// in the artifact instead of discarding evidence on the first failure.
	if (options.maxSessionErrors === 0) {
		try {
			checkPrimary(summary, {
				url: `https://${targetHost}:${plan.serverPort}`,
				sessions: plan.requestedSessions,
				duration: options.durationSec,
				dg: options.datagramsPerSec,
				st: options.streamsPerSec,
				maxErr: 0,
				maxStreamErrors: options.maxStreamErrors ?? 0,
				skipProbes: !!options.skipProbes,
				reader: !!options.readerRun,
			});
		} catch (error) {
			summary.evidenceError = String(error);
		}
	}
	return summary;
}

function currentGauges(
	servers: Array<ReturnType<typeof createServer>>,
): FinalGauges {
	return aggregateGauges(servers.map((server) => server.metricsSnapshot()));
}

async function waitForGauges(
	servers: Array<ReturnType<typeof createServer>>,
	timeoutMs: number,
	predicate: (gauges: FinalGauges) => boolean,
): Promise<FinalGauges> {
	const deadline = Date.now() + timeoutMs;
	let gauges = currentGauges(servers);
	while (!predicate(gauges) && Date.now() < deadline) {
		await Bun.sleep(100);
		gauges = currentGauges(servers);
	}
	return gauges;
}

function emptyOverloadEvidence(gauges: FinalGauges): OverloadEvidence {
	return {
		attemptedSessions: 0,
		acceptedSessions: 0,
		rejectedSessions: 0,
		limitExceededDelta: 0,
		rateLimitedDelta: 0,
		admissionShedCount: 0,
		steadyStateBeforeOverload: gauges,
		postOverloadGauges: gauges,
		recoveredGauges: null,
		recoveryDurationMs: 0,
	};
}

async function runOverloadPhase(
	config: ScaleCampaignConfig,
	clientBin: string,
	servers: Array<ReturnType<typeof createServer>>,
	serverSessionCaps: number[],
): Promise<{
	evidence: OverloadEvidence;
	clientSummaries: ClientSummary[];
	failures: string[];
}> {
	const overloadLaunches = normalizedClientLaunches(config);
	const steadyState = await waitForGauges(
		servers,
		Math.max(10_000, config.durationSec * 1_000),
		(gauges) => gauges.sessionsActive >= config.sessions,
	);
	if (steadyState.sessionsActive < config.sessions) {
		return {
			evidence: emptyOverloadEvidence(steadyState),
			clientSummaries: [],
			failures: [
				`overload phase could not start because steady sessions ${steadyState.sessionsActive} never reached configured capacity ${config.sessions}`,
			],
		};
	}

	const plans = servers
		.map((server, serverIndex) => ({
			clientIndex: config.clientCount + serverIndex,
			serverIndex,
			serverPort: server.address.port,
			requestedSessions:
				(serverSessionCaps[serverIndex] ?? 0) > 0
					? config.overloadSessionsPerServer
					: 0,
			launch: overloadLaunches[serverIndex % overloadLaunches.length] ?? {
				label: `overload-${serverIndex}`,
				commandPrefix: [],
			},
		}))
		.filter((plan) => plan.requestedSessions > 0);
	const overloadDurationSec = Math.max(
		1,
		Math.min(5, Math.floor(config.durationSec / 4)),
	);
	const clientSummaries = await Promise.all(
		plans.map((plan) =>
			runLoadClient(clientBin, plan, {
				durationSec: overloadDurationSec,
				datagramsPerSec: 0,
				streamsPerSec: 0,
				maxSessionErrors: plan.requestedSessions,
				skipProbes: true,
			}),
		),
	);
	const afterAttempts = currentGauges(servers);
	const limitExceededDelta = Math.max(
		0,
		afterAttempts.limitExceededCount - steadyState.limitExceededCount,
	);
	const rateLimitedDelta = Math.max(
		0,
		afterAttempts.rateLimitedCount - steadyState.rateLimitedCount,
	);
	// Sample recovery while the primary workload is still live. Waiting for the
	// primary client to exit first would make the steady-state comparator
	// meaningless: every session gauge would already be zero before recovery is
	// measured.
	const recoveryStartedAt = performance.now();
	const recoverySamples: NonNullable<OverloadEvidence["recoverySamples"]> = [];
	const postOverloadGauges = await waitForGauges(
		servers,
		config.overloadRecoveryTimeoutMs,
		(gauges) => {
			if (recoverySamples.length === 256) recoverySamples.shift();
			recoverySamples.push({
				elapsedMs: performance.now() - recoveryStartedAt,
				gauges,
			});
			return recoveredToSteadyBaseline(steadyState, gauges);
		},
	);
	const acceptedSessions = clientSummaries.reduce(
		(sum, summary) => sum + summary.okSessions,
		0,
	);
	const rejectedSessions = clientSummaries.reduce(
		(sum, summary) => sum + summary.sessionErrors,
		0,
	);
	const attemptedSessions = plans.reduce(
		(sum, plan) => sum + plan.requestedSessions,
		0,
	);
	const evidence: OverloadEvidence = {
		attemptedSessions,
		acceptedSessions,
		rejectedSessions,
		limitExceededDelta,
		rateLimitedDelta,
		admissionShedCount: limitExceededDelta + rateLimitedDelta,
		steadyStateBeforeOverload: steadyState,
		recoverySamples,
		postOverloadGauges,
		recoveredGauges: recoveredToSteadyBaseline(steadyState, postOverloadGauges)
			? postOverloadGauges
			: null,
		recoveryDurationMs: Number(
			(performance.now() - recoveryStartedAt).toFixed(3),
		),
	};
	return {
		evidence,
		clientSummaries,
		failures: overloadClientFailures(
			clientSummaries,
			plans.map((plan) => ({
				clientIndex: plan.clientIndex,
				serverPort: plan.serverPort,
				requestedSessions: plan.requestedSessions,
				duration: overloadDurationSec,
				url: `https://${plan.launch.urlHost?.trim() || DEFAULT_CLIENT_TARGET_HOST}:${plan.serverPort}`,
			})),
			evidence,
		),
	};
}

type CampaignCertificate = {
	certPem: string;
	keyPem: string;
};

type CampaignSessionHandler = Parameters<typeof createServer>[0]["onSession"];

function campaignServerOptions(
	cert: CampaignCertificate,
	port: number,
	sessionCap: number,
	overloadSessionsPerServer: number,
	onSession: CampaignSessionHandler,
	workload: Pick<ScaleCampaignConfig, "datagramsPerSec" | "streamsPerSec">,
) {
	const datagramRate = Math.max(
		sessionCap * Math.max(workload.datagramsPerSec, 1) * 2,
		10_000,
	);
	const streamRate = Math.max(
		sessionCap * Math.max(workload.streamsPerSec, 1) * 2,
		1_000,
	);
	return {
		port,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: {
			maxSessions: Math.max(sessionCap, 1),
			maxHandshakesInFlight: Math.max(
				sessionCap + overloadSessionsPerServer,
				256,
			),
		},
		rateLimits: {
			handshakesPerSec: Math.max(sessionCap * 2, 500),
			handshakesBurst: Math.max(sessionCap * 4, 1_000),
			handshakesBurstPerPrefix: Math.max(sessionCap * 4, 1_000),
			streamsPerSec: streamRate,
			streamsBurst: Math.max(streamRate * 2, 2_000),
			datagramsPerSec: datagramRate,
			datagramsBurst: Math.max(datagramRate * 2, 20_000),
		},
		onSession,
	};
}

async function warmNativeServerForRssBaseline(
	clientBin: string,
	cert: CampaignCertificate,
	config: ScaleCampaignConfig,
): Promise<{
	telemetry: RssWarmupTelemetry;
	allocatorRelief: AllocatorReliefTelemetry[];
}> {
	const warmupWorkload = warmupWorkloadPerServer();
	const warmupServers: ReturnType<typeof createServer>[] = [];
	const allocatorRelief: AllocatorReliefTelemetry[] = [];
	const warmupStreamTasks: Promise<void>[] = [];
	let streamWarmupStreamsOpened = 0;
	let streamWarmupSessions = 0;
	let datagramWarmupDatagramsReceived = 0;
	let datagramWarmupSessions = 0;
	let warmupClosed = false;
	try {
		for (let i = 0; i < config.serverCount; i++) {
			const receipt = warmupReceipt();
			warmupServers.push(
				createServer(
					campaignServerOptions(
						cert,
						0,
						warmupWorkload.sessions,
						0,
						(session) => {
							const deadline = Date.now() + 5_000;
							if (config.datagramsPerSec > 0) {
								const task = drainSessionDatagramsBeforeDeadline(
									session,
									deadline,
									(count) => {
										datagramWarmupDatagramsReceived += count;
										receipt.record();
									},
								);
								warmupStreamTasks.push(task);
								task.catch(() => undefined);
							}
							if (config.streamsPerSec > 0) {
								const task = drainSessionStreamsBeforeDeadline(
									session,
									deadline,
									() => {
										streamWarmupStreamsOpened += 1;
									},
								);
								warmupStreamTasks.push(task);
								task.catch(() => undefined);
							}
						},
						warmupWorkload,
					),
				),
			);
			if (config.streamsPerSec > 0) {
				const warmupSessions = warmupWorkload.sessions;
				streamWarmupSessions += warmupSessions;
				if (config.datagramsPerSec > 0) {
					datagramWarmupSessions += warmupSessions;
				}
				const datagramsBefore = datagramWarmupDatagramsReceived;
				const launch = normalizedClientLaunches(config)[0] ?? {
					label: "rss-stream-warmup",
					commandPrefix: [],
					urlHost: DEFAULT_CLIENT_TARGET_HOST,
				};
				const warmupSummary = await runLoadClient(
					clientBin,
					{
						clientIndex: -1,
						serverIndex: i,
						serverPort: warmupServers[i]?.address.port ?? 0,
						requestedSessions: warmupSessions,
						launch,
					},
					{
						durationSec: 1,
						datagramsPerSec:
							config.datagramsPerSec > 0 ? warmupWorkload.datagramsPerSec : 0,
						streamsPerSec: warmupWorkload.streamsPerSec,
						maxSessionErrors: 0,
						skipProbes: true,
					},
				);
				if (config.datagramsPerSec > 0 && warmupSummary.datagramsSent > 0)
					await receipt.wait();
				if (
					warmupSummary.evidenceError ||
					warmupSummary.okSessions !== warmupSessions ||
					(warmupSummary.loadStreamsOpened ?? warmupSummary.streamsOpened) <=
						0 ||
					warmupSummary.streamErrors > 0 ||
					warmupSummary.datagramErrors > 0 ||
					(config.datagramsPerSec > 0 &&
						datagramWarmupDatagramsReceived <= datagramsBefore)
				) {
					throw new Error(
						`RSS stream warmup failed on server ${i}: ${JSON.stringify(warmupSummary)}`,
					);
				}
			}
			if (config.streamsPerSec <= 0 && config.datagramsPerSec > 0) {
				const warmupSessions = warmupWorkload.sessions;
				datagramWarmupSessions += warmupSessions;
				const datagramsBefore = datagramWarmupDatagramsReceived;
				const launch = normalizedClientLaunches(config)[0] ?? {
					label: "rss-datagram-warmup",
					commandPrefix: [],
					urlHost: DEFAULT_CLIENT_TARGET_HOST,
				};
				const warmupSummary = await runLoadClient(
					clientBin,
					{
						clientIndex: -1,
						serverIndex: i,
						serverPort: warmupServers[i]?.address.port ?? 0,
						requestedSessions: warmupSessions,
						launch,
					},
					{
						durationSec: 1,
						datagramsPerSec: warmupWorkload.datagramsPerSec,
						streamsPerSec: 0,
						maxSessionErrors: 0,
						skipProbes: true,
					},
				);
				if (config.datagramsPerSec > 0 && warmupSummary.datagramsSent > 0)
					await receipt.wait();
				if (
					warmupSummary.evidenceError ||
					warmupSummary.okSessions !== warmupSessions ||
					warmupSummary.datagramsSent <= 0 ||
					warmupSummary.datagramErrors > 0 ||
					datagramWarmupDatagramsReceived <= datagramsBefore
				) {
					throw new Error(
						`RSS datagram warmup failed on server ${i}: ${JSON.stringify(warmupSummary)}`,
					);
				}
			}
		}
		const warmupDeadline = Date.now() + SERVER_CLOSE_TIMEOUT_MS;
		const warmupGauges = await waitForGauges(
			warmupServers,
			SERVER_CLOSE_TIMEOUT_MS,
			warmupIdle,
		);
		await verifyWarmupDrains(warmupGauges, warmupStreamTasks, warmupDeadline);
		const warmupCloseResults = await Promise.all(
			warmupServers.map((server) =>
				awaitWithTimeout(
					"rss baseline server.close",
					server.close(),
					SERVER_CLOSE_TIMEOUT_MS,
				),
			),
		);
		for (const result of warmupCloseResults) {
			const relief = toAllocatorReliefTelemetry("warmup", result);
			if (relief) allocatorRelief.push(relief);
		}
		warmupClosed = true;
		await Bun.sleep(250);
	} finally {
		if (!warmupClosed) {
			await Promise.allSettled(
				warmupServers.map((server) =>
					awaitWithTimeout(
						"rss baseline server.close",
						server.close(),
						SERVER_CLOSE_TIMEOUT_MS,
					),
				),
			);
		}
	}
	return {
		telemetry: {
			kind: "same-process-native-server-create-close",
			serverWarmupCycles: 1,
			serversWarmed: config.serverCount,
			sameProcess: true,
			streamStackWarmed: config.streamsPerSec > 0,
			streamWarmupSessions,
			streamWarmupStreamsOpened,
			datagramStackWarmed: config.datagramsPerSec > 0,
			datagramWarmupSessions,
			datagramWarmupDatagramsReceived,
			nativeClientPrewarmed: false,
			allocatorReliefApplied: allocatorReliefApplied(
				allocatorRelief,
				config.serverCount,
			),
			processRestarted: false,
		},
		allocatorRelief,
	};
}

async function runOneCampaign(
	config: ScaleCampaignConfig,
): Promise<RunSummary> {
	const cert = generateLocalhostCert();
	if (!cert) {
		throw new Error("distributed-scale: failed to generate localhost TLS cert");
	}
	const servers: ReturnType<typeof createServer>[] = [];
	let serversClosed = false;
	try {
		const configFailures = validateScaleCampaignConfig(config);
		if (configFailures.length > 0) {
			throw new Error(configFailures.join("\n"));
		}

		const failures: string[] = [];
		const mainClientPlans = buildMainClientPlans(config);
		const rampMs =
			config.sessions >= 10000 && config.workloadMode === "probe" ? 16000 : 0;
		const clientBin = await ensureClientBinary(rampMs > 0);
		const serverSessionCaps = Array.from(
			{ length: config.serverCount },
			(_, serverIndex) =>
				mainClientPlans
					.filter((plan) => plan.serverIndex === serverIndex)
					.reduce((sum, plan) => sum + plan.requestedSessions, 0),
		);
		const metricsSnapshotters: Array<
			() => ReturnType<ReturnType<typeof createServer>["metricsSnapshot"]>
		> = [];
		const serverObservedPeerIps = new Set<string>();
		const coldStartMemory = await sampleComparatorMemory();
		let serviceReadyMemory = coldStartMemory;
		let peakMemory = coldStartMemory;
		let preCloseMemory = coldStartMemory;
		let postCloseMemory = coldStartMemory;
		let peakRssMb = coldStartMemory.rssMb;
		let peakLiveSessions = 0;
		let peakStreams = 0;
		let peakQueuedBytesGlobal = 0;
		let serverDatagramSends = 0;
		let probeBatchTail = 0;
		let serverDatagramsReceived = 0;
		const readerCounts: ReaderCounts = {};
		const readerRun = crypto.randomUUID();
		const serverDatagramsReceivedByPort: Record<string, number> = {};
		let serverBidiStreamsOpened = 0;
		let serverUniStreamsOpened = 0;
		let serverStreamsAccepted = 0;
		const serverStreamsAcceptedByPort: Record<string, number> = {};
		let serverDatagramErrors = 0;
		let serverStreamErrors = 0;
		let liveSetHeldMs = 0;
		let liveSetStartedAt: number | null = null;
		let finalGauges: FinalGauges = aggregateGauges([]);
		let nativeOwnerTelemetry = buildNativeOwnerTelemetry([], []);
		const drains = new WorkloadDrains();
		const reviewRequired: string[] = [];
		const allocatorRelief: AllocatorReliefTelemetry[] = [];
		let warmupTelemetry: RssWarmupTelemetry = {
			kind: "not-run",
			serverWarmupCycles: 0,
			serversWarmed: 0,
			sameProcess: false,
			streamStackWarmed: false,
			streamWarmupSessions: 0,
			streamWarmupStreamsOpened: 0,
			datagramStackWarmed: false,
			datagramWarmupSessions: 0,
			datagramWarmupDatagramsReceived: 0,
			nativeClientPrewarmed: false,
			allocatorReliefApplied: false,
			processRestarted: false,
		};

		const warmup = await warmNativeServerForRssBaseline(
			clientBin,
			cert,
			config,
		);
		warmupTelemetry = warmup.telemetry;
		allocatorRelief.push(...warmup.allocatorRelief);
		serviceReadyMemory = await sampleComparatorMemory();
		preCloseMemory = serviceReadyMemory;
		postCloseMemory = serviceReadyMemory;
		if (serviceReadyMemory.rssMb > peakMemory.rssMb) {
			peakMemory = serviceReadyMemory;
		}
		peakRssMb = Math.max(peakRssMb, serviceReadyMemory.rssMb);

		for (let i = 0; i < config.serverCount; i++) {
			const bindPort = config.basePort === 0 ? 0 : config.basePort + i;
			const sessionCap = serverSessionCaps[i] ?? 0;
			let serverDatagramProbeDone = false;
			let serverStreamProbeDone = false;
			servers.push(
				createServer(
					campaignServerOptions(
						cert,
						bindPort,
						sessionCap,
						config.overloadSessionsPerServer,
						(session) => {
							if (drains.sealed) {
								failures.push(
									"server session admitted after workload drain seal",
								);
								session.close();
								return;
							}
							serverObservedPeerIps.add(session.peer.ip);
							const port = servers[i]!.address.port;
							const portKey = String(port);
							const countDatagram = (count = 1) => {
								serverDatagramsReceived += count;
								serverDatagramsReceivedByPort[portKey] =
									(serverDatagramsReceivedByPort[portKey] ?? 0) + count;
							};
							const recordEcho = (tail: number) => {
								serverDatagramSends++;
								probeBatchTail += tail;
							};
							const countStream = () => {
								serverStreamsAccepted += 1;
								serverStreamsAcceptedByPort[portKey] =
									(serverStreamsAcceptedByPort[portKey] ?? 0) + 1;
							};
							const drainDeadline =
								Date.now() +
								rampMs +
								Math.max(5_000, config.durationSec * 1_000 + 5_000);
							let sessionDatagramProbeSent = false;
							if (
								config.datagramsPerSec > 0 &&
								(config.workloadMode === "drain-all" ||
									config.workloadMode === "single-reader" ||
									(config.workloadMode === "unread-pressure" &&
										!serverDatagramProbeDone))
							) {
								const selected = !serverDatagramProbeDone;
								serverDatagramProbeDone = true;
								const task = (async () => {
									if (config.workloadMode === "single-reader") {
										readerCounts[portKey] ??= {
											expected: config.datagramsPerSec * config.durationSec,
											delivered: 0,
											discarded: 0,
										};
									}
									const counts = readerCounts[portKey];
									const sequence =
										counts && selected
											? new ReaderSequence(counts.expected)
											: undefined;
									if (counts && !selected) {
										await drainSessionDatagramsBeforeDeadline(
											session,
											drainDeadline,
											(count) => {
												counts.discarded += count;
												countDatagram(count);
											},
											true,
										);
										return;
									}
									if (config.workloadMode === "drain-all") {
										await echoProbeAndDrain(
											session,
											drainDeadline,
											countDatagram,
											recordEcho,
										);
										return;
									}

									const iterator = session
										.incomingDatagrams()
										[Symbol.asyncIterator]();
									try {
										while (Date.now() < drainDeadline) {
											const next = iterator.next();
											const result = await nextBeforeDeadline(
												next,
												drainDeadline,
											);
											if (!result || result.done) break;
											countDatagram();
											if (counts && sequence) {
												sequence.accept(result.value, readerRun);
												counts.id = sequence.id;
												counts.max = sequence.max;
												counts.delivered++;
											}
											if (!sessionDatagramProbeSent) {
												const data = result.value;
												await session.sendDatagram(data);
												serverDatagramSends += 1;
												sessionDatagramProbeSent = true;
											}
										}
									} finally {
										await iterator.return?.();
									}
								})();
								drains.track(task);
								task.catch((error) => {
									serverDatagramErrors += 1;
									failures.push(
										`server datagram exercise failed on port ${port}: ${error instanceof Error ? error.message : String(error)}`,
									);
								});
							}
							if (
								(config.workloadMode === "drain-all" ||
									config.workloadMode === "single-reader") &&
								config.streamsPerSec > 0
							) {
								const task = drainSessionStreamsBeforeDeadline(
									session,
									drainDeadline,
									countStream,
								);
								drains.track(task);
								task.catch((error) => {
									serverStreamErrors += 1;
									failures.push(
										`server stream drain failed on port ${port}: ${error instanceof Error ? error.message : String(error)}`,
									);
								});
							}
							if (
								config.workloadMode === "probe" &&
								config.datagramsPerSec > 0
							) {
								const task = echoProbeAndDrain(
									session,
									drainDeadline,
									countDatagram,
									recordEcho,
								);
								drains.track(task);
								task.catch((error) => {
									serverDatagramErrors += 1;
									failures.push(
										`server datagram exercise failed on port ${port}: ${error instanceof Error ? error.message : String(error)}`,
									);
								});
							}
							if (config.workloadMode === "probe" && config.streamsPerSec > 0) {
								const task = runProbeStreamHandlers(
									session,
									drainDeadline,
									countStream,
									() => {
										serverBidiStreamsOpened += 1;
									},
									() => {
										serverUniStreamsOpened += 1;
									},
								);
								drains.track(task);
								task.catch((error) => {
									serverStreamErrors += 1;
									failures.push(
										`server stream probe failed on port ${port}: ${error instanceof Error ? error.message : String(error)}`,
									);
								});
							} else if (config.streamsPerSec > 0 && !serverStreamProbeDone) {
								serverStreamProbeDone = true;
								const task = exerciseServerStreamProbe(
									session,
									new TextEncoder().encode(`server-probe:${port}`),
									() => {
										serverBidiStreamsOpened += 1;
									},
									() => {
										serverUniStreamsOpened += 1;
									},
								);
								drains.track(task);
								task.catch((error) => {
									serverStreamErrors += 1;
									failures.push(
										`server stream exercise failed on port ${port}: ${error instanceof Error ? error.message : String(error)}`,
									);
								});
							}
						},
						config,
					),
				),
			);
		}

		metricsSnapshotters.push(
			...servers.map((server) => server.metricsSnapshot),
		);

		await Bun.sleep(1_500);

		let measureFrom = Number.POSITIVE_INFINITY;
		let polling = true;
		const poller = (async () => {
			while (polling) {
				const snapshots = servers.map((server) => server.metricsSnapshot());
				const gauges = aggregateGauges(snapshots);
				finalGauges = gauges;
				const measuring = performance.now() >= measureFrom;
				if (measuring)
					peakLiveSessions = Math.max(peakLiveSessions, gauges.sessionsActive);
				peakStreams = Math.max(peakStreams, gauges.streamsActive);
				peakQueuedBytesGlobal = Math.max(
					peakQueuedBytesGlobal,
					gauges.queuedBytesGlobal,
				);
				const memorySample = getMemorySample();
				if (memorySample.rssMb > peakMemory.rssMb) {
					peakMemory = memorySample;
				}
				peakRssMb = Math.max(peakRssMb, memorySample.rssMb);
				if (measuring && gauges.sessionsActive >= config.minLiveSessions) {
					if (liveSetStartedAt == null) {
						liveSetStartedAt = Date.now();
					}
					liveSetHeldMs = Math.max(
						liveSetHeldMs,
						Date.now() - liveSetStartedAt,
					);
				} else {
					liveSetStartedAt = null;
				}

				for (const server of servers) {
					const snapshot = server.metricsSnapshot();
					if (
						snapshot.queuedBytesGlobal > DEFAULT_LIMITS.maxQueuedBytesGlobal
					) {
						failures.push(
							`queuedBytesGlobal exceeded authoritative default limit on port ${server.address.port}: ${snapshot.queuedBytesGlobal}`,
						);
					}
					if (
						[
							snapshot.sessionsActive,
							snapshot.sessionTasksActive,
							snapshot.streamTasksActive,
							snapshot.streamsActive,
							snapshot.queuedBytesGlobal,
							snapshot.rateLimitedCount,
							snapshot.limitExceededCount,
						].some((value) => !Number.isFinite(value) || value < 0)
					) {
						failures.push(
							`non-finite or negative counter observed on port ${server.address.port}`,
						);
					}
				}
				await Bun.sleep(1_000);
			}
		})();

		const clientPromise = Promise.all(
			mainClientPlans
				.map(({ serverIndex, ...rest }) => ({
					...rest,
					serverIndex,
					serverPort: servers[serverIndex]!.address.port,
				}))
				.map((plan) =>
					runLoadClient(clientBin, plan, {
						rampMs,
						durationSec: config.durationSec,
						datagramsPerSec: config.datagramsPerSec,
						datagramGroup: config.datagramGroup,
						streamsPerSec: config.streamsPerSec,
						maxSessionErrors: 0,
						// A loose per-client ceiling so the client does not exit 1
						// before the campaign-level maxStreamErrorRate check (which
						// knows the real streamsOpened) can adjudicate. 0 stays 0
						// when the rate is 0, keeping release-grade runs strict.
						maxStreamErrors:
							config.maxStreamErrorRate > 0
								? Math.max(
										8,
										Math.ceil(
											plan.requestedSessions *
												Math.max(config.streamsPerSec, 1) *
												config.durationSec *
												config.maxStreamErrorRate *
												2,
										),
									)
								: 0,
						skipProbes: config.workloadMode !== "probe",
						readerRun:
							config.workloadMode === "single-reader" ? readerRun : undefined,
					}),
				),
		);
		// Count live sessions only during the workload, never during the connection ramp.
		measureFrom = performance.now() + rampMs;
		const overloadPromise = (async () => {
			if (rampMs) await Bun.sleep(rampMs);
			return runOverloadPhase(config, clientBin, servers, serverSessionCaps);
		})();
		const [clientSummaries, overloadResult] = await Promise.all([
			clientPromise,
			overloadPromise,
		]);
		polling = false;
		await poller;
		failures.push(...overloadResult.failures);
		failures.push(...evaluateOverloadEvidence(overloadResult.evidence));

		const totalRequestedSessions = clientSummaries.reduce(
			(sum, summary) => sum + summary.requestedSessions,
			0,
		);
		const totalOkSessions = clientSummaries.reduce(
			(sum, summary) => sum + summary.okSessions,
			0,
		);
		const globalSuccessRate =
			totalRequestedSessions === 0
				? 0
				: totalOkSessions / totalRequestedSessions;
		const rates = clientSummaries.map((summary) => summary.successRate);
		const fairnessGap =
			rates.length === 0 ? 0 : Math.max(...rates) - Math.min(...rates);
		const sourceIdentityProof = buildSourceIdentityProof(serverObservedPeerIps);
		const { sourceIdentityCount, sourcePrefixCount } = sourceIdentityProof;
		const { admissionShedCount } = overloadResult.evidence;

		for (const summary of clientSummaries) {
			if (summary.evidenceError)
				failures.push(
					`load-client ${summary.clientIndex}: ${summary.evidenceError}`,
				);
			if (rampMs) failures.push(...rampWorkloadFailures(config, summary));
			if (summary.exitCode !== 0) {
				failures.push(
					`load-client ${summary.clientIndex} against ${summary.serverPort} exited ${summary.exitCode}: ${summary.stderr || "no stderr"}`,
				);
			}
			if (!summary.evidenceError && summary.okSessions === 0) {
				failures.push(
					`load-client ${summary.clientIndex} on ${summary.serverPort} established zero sessions`,
				);
			}
			const streamErrorBudget = Math.floor(
				summary.streamsOpened * config.maxStreamErrorRate,
			);
			if (
				summary.datagramErrors > 0 ||
				summary.streamErrors > streamErrorBudget
			) {
				failures.push(
					`load-client ${summary.clientIndex} on ${summary.serverPort} reported datagramErrors=${summary.datagramErrors} streamErrors=${summary.streamErrors} (budget ${streamErrorBudget} of ${summary.streamsOpened} @ ${config.maxStreamErrorRate})`,
				);
			}
		}

		const incomplete = clientSummaries.some((client) => client.evidenceError);
		if (incomplete)
			failures.push(
				"client admission and fairness unknown: incomplete primary evidence",
			);
		else if (globalSuccessRate < config.minSuccessRate) {
			failures.push(
				`global success rate ${globalSuccessRate.toFixed(4)} below required ${config.minSuccessRate.toFixed(4)}`,
			);
		}
		if (!incomplete && fairnessGap > config.maxFairnessGap) {
			failures.push(
				`fairness gap ${fairnessGap.toFixed(4)} exceeded ${config.maxFairnessGap.toFixed(4)}`,
			);
		}
		failures.push(
			...evaluateSourceIdentityProof(
				sourceIdentityProof,
				config.minSourceIdentityCount,
			),
		);
		if (peakLiveSessions < config.minLiveSessions) {
			failures.push(
				`peakLiveSessions ${peakLiveSessions} below required ${config.minLiveSessions}`,
			);
		}
		if (liveSetHeldMs < config.minLiveSetHoldMs) {
			failures.push(
				`liveSetHeldMs ${liveSetHeldMs} below required ${config.minLiveSetHoldMs}`,
			);
		}
		if (peakRssMb > config.maxRssMb) {
			failures.push(
				`peak RSS ${peakRssMb.toFixed(2)}MB exceeded cap ${config.maxRssMb.toFixed(2)}MB`,
			);
		}

		const preCloseSnapshots = servers.map((server) => server.metricsSnapshot());
		nativeOwnerTelemetry = buildNativeOwnerTelemetry(preCloseSnapshots, []);
		const serverEndpoints = servers.map((server) => ({ ...server.address }));
		const ports = serverEndpoints.map((endpoint) => endpoint.port);
		const handshake = portLatency(
			ports,
			preCloseSnapshots.map((s) => s.handshakeLatency),
		);
		const enqueue = portLatency(
			ports,
			preCloseSnapshots.map((s) => s.datagramEnqueueLatency),
		);
		const opening = portLatency(
			ports,
			preCloseSnapshots.map((s) => s.streamOpenLatency),
		);
		const p99Handshake = handshake.worst;
		const p99Datagram = enqueue.worst;
		const p99Stream = opening.worst;

		const drainSettledBeforeEvidence = await drains.sealAndWait(5_000);
		if (drainSettledBeforeEvidence === null) {
			failures.push("server workload drains did not settle within 5000ms");
		}

		// Freeze the workload evidence synchronously at the drain boundary:
		// producers that outlive the seal keep mutating the live counters for
		// live failure collection, but grading and the artifact see one frozen
		// copy, and all timeouts stay exactly as before.
		const frozenWorkload = snapshotWorkloadEvidence({
			probeBatchTail,
			serverDatagramSends,
			serverDatagramsReceived,
			readerCounts,
			serverDatagramsReceivedByPort,
			serverBidiStreamsOpened,
			serverUniStreamsOpened,
			serverStreamsAccepted,
			serverStreamsAcceptedByPort,
			serverDatagramErrors,
			serverStreamErrors,
		});

		failures.push(
			...evaluateWorkloadEvidence({
				datagramsPerSec: config.datagramsPerSec,
				streamsPerSec: config.streamsPerSec,
				workloadMode: config.workloadMode,
				minDeliveryRatio: config.minDeliveryRatio,
				clientSummaries,
				...frozenWorkload,
				p99HandshakeMs: p99Handshake,
				p99DatagramEnqueueMs: p99Datagram,
				p99StreamOpenMs: p99Stream,
			}),
		);
		if (p99Handshake != null && p99Handshake > config.p99HandshakeMs) {
			failures.push(
				`handshake p99 ${p99Handshake.toFixed(3)}ms exceeded ${config.p99HandshakeMs.toFixed(3)}ms`,
			);
		}
		if (p99Datagram != null && p99Datagram > config.p99DatagramEnqueueMs) {
			failures.push(
				`datagram enqueue p99 ${p99Datagram.toFixed(3)}ms exceeded ${config.p99DatagramEnqueueMs.toFixed(3)}ms`,
			);
		}
		if (p99Stream != null && p99Stream > config.p99StreamOpenMs) {
			failures.push(
				`stream open p99 ${p99Stream.toFixed(3)}ms exceeded ${config.p99StreamOpenMs.toFixed(3)}ms`,
			);
		}
		preCloseMemory = await sampleComparatorMemory();

		const closeStartedAt = performance.now();
		const closeResults = await Promise.all(
			servers.map((server) => closeCampaignServer(server)),
		);
		for (const result of closeResults) {
			const relief = toAllocatorReliefTelemetry("campaign", result);
			if (relief) allocatorRelief.push(relief);
		}
		serversClosed = true;
		const closeDurationMs = Number(
			(performance.now() - closeStartedAt).toFixed(3),
		);
		servers.length = 0;
		if (typeof Bun.gc === "function") {
			for (let pass = 0; pass < 3; pass += 1) {
				Bun.gc(true);
				await new Promise<void>((resolve) => setImmediate(resolve));
				await Bun.sleep(100);
			}
		}

		await Bun.sleep(250);
		// Allow settled session callbacks and N-API wrapper finalizers to run
		// before taking the diagnostic owner snapshot. Poll the native handle
		// counters instead of relying on a fixed delay: Node pull callbacks can
		// settle after the transport gauges are already zero, and sampling during
		// that short window would misclassify a transient wrapper-retention state
		// as a native owner leak.
		let postCloseSnapshots = metricsSnapshotters.map((snapshot) => snapshot());
		const nativeDrainDeadline = Date.now() + SERVER_CLOSE_TIMEOUT_MS;
		while (Date.now() < nativeDrainDeadline) {
			const nativeTelemetryAvailable = postCloseSnapshots.every((snapshot) =>
				[
					snapshot.nativeSessionRegistryEntries,
					snapshot.nativeTrackedTasks,
					snapshot.nativeRateLimitEntries,
					snapshot.nativeBidiHandlesLive,
					snapshot.nativeUniSendHandlesLive,
					snapshot.nativeUniRecvHandlesLive,
				].every((value) => typeof value === "number"),
			);
			if (
				!nativeTelemetryAvailable ||
				postCloseSnapshots.every((snapshot) =>
					[
						snapshot.nativeSessionRegistryEntries,
						snapshot.nativeTrackedTasks,
						snapshot.nativeRateLimitEntries,
						snapshot.nativeBidiHandlesLive,
						snapshot.nativeUniSendHandlesLive,
						snapshot.nativeUniRecvHandlesLive,
					].every((value) => value === 0),
				)
			) {
				break;
			}
			await Bun.sleep(100);
			postCloseSnapshots = metricsSnapshotters.map((snapshot) => snapshot());
		}
		const nativeTelemetryStillLiveBeforeGc = postCloseSnapshots.some(
			(snapshot) =>
				[
					snapshot.nativeSessionRegistryEntries,
					snapshot.nativeTrackedTasks,
					snapshot.nativeRateLimitEntries,
					snapshot.nativeBidiHandlesLive,
					snapshot.nativeUniSendHandlesLive,
					snapshot.nativeUniRecvHandlesLive,
				].some((value) => typeof value === "number" && value > 0),
		);
		if (typeof Bun.gc === "function") {
			for (let pass = 0; pass < 3; pass += 1) {
				Bun.gc(true);
				await new Promise<void>((resolve) => setImmediate(resolve));
				await Bun.sleep(100);
			}
		}
		postCloseSnapshots = metricsSnapshotters.map((snapshot) => snapshot());
		const nativeTelemetryStillLiveAfterGc = postCloseSnapshots.some(
			(snapshot) =>
				[
					snapshot.nativeSessionRegistryEntries,
					snapshot.nativeTrackedTasks,
					snapshot.nativeRateLimitEntries,
					snapshot.nativeBidiHandlesLive,
					snapshot.nativeUniSendHandlesLive,
					snapshot.nativeUniRecvHandlesLive,
				].some((value) => typeof value === "number" && value > 0),
		);
		// Drop all JS references to closed native handles before measuring residency. Keeping these wrappers alive would
		// make the evidence measure harness retention instead of server close.
		metricsSnapshotters.length = 0;
		if (typeof Bun.gc === "function") {
			for (let pass = 0; pass < 3; pass += 1) {
				Bun.gc(true);
				await Bun.sleep(100);
			}
		}
		await Bun.sleep(100);
		const globalNativeHandles =
			__TESTING__.nativeStreamHandlesSnapshotForTests();
		if (globalNativeHandles && postCloseSnapshots.length > 0) {
			for (const snapshot of postCloseSnapshots) {
				snapshot.nativeBidiHandlesLive = globalNativeHandles.bidiHandlesLive;
				snapshot.nativeUniSendHandlesLive =
					globalNativeHandles.uniSendHandlesLive;
				snapshot.nativeUniRecvHandlesLive =
					globalNativeHandles.uniRecvHandlesLive;
			}
		}
		const nativeTelemetryStillLive = postCloseSnapshots.some((snapshot) =>
			[
				snapshot.nativeSessionRegistryEntries,
				snapshot.nativeTrackedTasks,
				snapshot.nativeRateLimitEntries,
				snapshot.nativeBidiHandlesLive,
				snapshot.nativeUniSendHandlesLive,
				snapshot.nativeUniRecvHandlesLive,
			].some((value) => typeof value === "number" && value > 0),
		);
		if (nativeTelemetryStillLive) {
			failures.push(
				`native owner telemetry remained live after finalizer cleanup (pre-GC=${nativeTelemetryStillLiveBeforeGc}, after-GC=${nativeTelemetryStillLiveAfterGc}): ${JSON.stringify(postCloseSnapshots)}`,
			);
		}
		nativeOwnerTelemetry = buildNativeOwnerTelemetry(
			preCloseSnapshots,
			postCloseSnapshots,
		);
		finalGauges = aggregateGauges(postCloseSnapshots);
		// All logical owners are proven drained and JS references are collected;
		// the post-close sample uses the same symmetric purge+settle procedure
		// as every other comparator sample.
		postCloseMemory = await sampleComparatorMemory();
		const finalRssMb = postCloseMemory.rssMb;
		const memory = buildMemoryTelemetry({
			coldStart: coldStartMemory,
			serviceReady: serviceReadyMemory,
			peak: peakMemory,
			preClose: preCloseMemory,
			postClose: postCloseMemory,
			warmup: warmupTelemetry,
			allocatorRelief,
			coldStartDiagnosticThreshold: coldStartDiagnosticThreshold(config),
		});

		if (
			finalGauges.sessionsActive !== 0 ||
			finalGauges.sessionTasksActive !== 0 ||
			finalGauges.streamTasksActive !== 0 ||
			finalGauges.handshakesInFlight !== 0 ||
			finalGauges.streamsActive !== 0 ||
			finalGauges.queuedBytesGlobal !== 0
		) {
			failures.push(
				`final gauges did not recover to baseline: ${JSON.stringify(finalGauges)}`,
			);
		}
		if (
			chargedMb(memory.postClose) >
			chargedMb(memory.recoveryBaseline) * config.maxRecoveryRssRatio
		) {
			failures.push(
				`charged memory did not recover near service-ready baseline (${memory.chargedMetric}): serviceReady=${chargedMb(memory.recoveryBaseline).toFixed(2)}MB final=${chargedMb(memory.postClose).toFixed(2)}MB ratio=${(chargedMb(memory.postClose) / chargedMb(memory.recoveryBaseline)).toFixed(3)} (rss ratio ${memory.serviceReadyRecoveryRatioRss?.toFixed(3) ?? "n/a"} recorded as diagnostic)`,
			);
		}
		if (memory.coldStartDiagnostic.status === "review-required") {
			reviewRequired.push(
				`cold-start residency delta requires review: delta=${memory.coldStartDiagnostic.deltaMb?.toFixed(2) ?? "n/a"}MB cap=${memory.coldStartDiagnostic.capMb.toFixed(1)}MB (informational ratio=${memory.coldStartDiagnostic.ratio?.toFixed(3) ?? "n/a"})`,
			);
		}

		// Independent final copy at report time: producers that moved counters
		// after the freeze show up as deltas that can only fail the campaign,
		// and producers still outstanding are labelled unknown.
		const lateAssessment = lateWorkloadAssessment(
			frozenWorkload,
			snapshotWorkloadEvidence({
				probeBatchTail,
				serverDatagramSends,
				serverDatagramsReceived,
				readerCounts,
				serverDatagramsReceivedByPort,
				serverBidiStreamsOpened,
				serverUniStreamsOpened,
				serverStreamsAccepted,
				serverStreamsAcceptedByPort,
				serverDatagramErrors,
				serverStreamErrors,
			}),
			drains.pending,
		);
		failures.push(...lateAssessment.failures);

		return {
			serverEndpoints,
			label: config.label,
			rampMs,
			sessions: config.sessions,
			durationSec: config.durationSec,
			serverCount: config.serverCount,
			clientCount: config.clientCount,
			totalRequestedSessions,
			totalOkSessions,
			globalSuccessRate: Number(globalSuccessRate.toFixed(4)),
			fairnessGap: Number(fairnessGap.toFixed(4)),
			peakLiveSessions,
			peakStreams,
			peakQueuedBytesGlobal,
			peakRssMb: Number(peakRssMb.toFixed(3)),
			finalRssMb: Number(finalRssMb.toFixed(3)),
			...workloadArtifactFields(frozenWorkload, config.workloadMode),
			lateWorkload: lateAssessment.report,
			sourceIdentityCount,
			sourcePrefixCount,
			sourceIdentityProof,
			liveSetHeldMs,
			admissionShedCount,
			overloadEvidence: overloadResult.evidence,
			overloadClientSummaries: overloadResult.clientSummaries,
			closeDurationMs,
			finalGauges,
			memory,
			nativeOwnerTelemetry,
			trafficAttribution: {
				serverLatencyScope: "campaign-including-setup",
				clientWorkload: clientSummaries.map((summary) =>
					measuredClientTraffic(summary, config.workloadMode),
				),
			},
			latencyByPort: {
				handshake: handshake.evidence,
				datagramEnqueue: enqueue.evidence,
				streamOpen: opening.evidence,
			},
			latencySnapshotsByPort: preCloseSnapshots.map((snapshot, i) => ({
				port: ports[i]!,
				handshake: snapshot.handshakeLatency ?? null,
				datagramEnqueue: snapshot.datagramEnqueueLatency ?? null,
				streamOpen: snapshot.streamOpenLatency ?? null,
			})),
			p99HandshakeMs: p99Handshake,
			p99DatagramEnqueueMs: p99Datagram,
			p99StreamOpenMs: p99Stream,
			clientSummaries,
			failures: [...failures],
			reviewRequired,
		};
	} finally {
		if (!serversClosed) {
			await Promise.allSettled(
				servers.map((server) => closeCampaignServer(server)),
			);
		}
		cert.cleanup();
	}
}

function h7Settings() {
	return {
		batchRequested: process.env.WEBTRANSPORT_DATAGRAM_BATCH ?? null,
		diagnosticsRequested:
			process.env.WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS ?? null,
		payloadRequested: process.env.WEBTRANSPORT_PAYLOAD_DELIVERY ?? null,
		...__TESTING__.datagramBatchConfigForTests(),
		payload: __TESTING__.nativePayloadDeliveryModeForTests(),
	};
}
export function h7Failures(
	c: ScaleCampaignConfig,
	source = sourceMetadata(),
	settings = h7Settings(),
	expected = process.env.LOAD_SCALE_EXPECTED_SHA,
) {
	const failures: string[] = [];
	if (
		!expected ||
		!/^[a-f0-9]{40}$/.test(expected) ||
		expected !== source.sha ||
		source.dirty !== false
	)
		failures.push("H7 requires a clean expected SHA");
	if (
		settings.batchRequested !== "64" ||
		settings.batchSize !== 64 ||
		settings.diagnosticsRequested !== null ||
		settings.diagnosticsEnabled ||
		settings.payloadRequested !== null ||
		settings.payload !== "arraybuffer"
	)
		failures.push("H7 requires default delivery with batch 64");
	if (
		!["single-reader", "drain-all"].includes(c.workloadMode) ||
		c.sessions !== 200 ||
		c.durationSec !== 180 ||
		c.serverCount !== 1 ||
		c.clientCount !== 1 ||
		c.datagramsPerSec !== 1000 ||
		c.streamsPerSec !== 5 ||
		!(c.minDeliveryRatio >= 0.95) ||
		c.minSuccessRate !== 1 ||
		!(c.maxRssMb <= 1024) ||
		!(c.maxRecoveryRssRatio <= 1.25) ||
		c.maxStreamErrorRate !== 0 ||
		CLIENT_BIN_OVERRIDE !== null ||
		acknowledgedReviewRequested()
	)
		failures.push("invalid H7 workload");
	if (c.datagramGroup !== undefined)
		failures.push("H7 refuses grouped datagrams");
	return failures;
}

export async function runScaleCampaign(config: ScaleCampaignConfig) {
	if (
		acknowledgedReviewRequested() &&
		config.artifactPath.includes(".release-evidence")
	) {
		throw new Error(
			"LOAD_SCALE_ACK_REVIEW=1 is refused for artifacts under .release-evidence/: release evidence must never carry acknowledged review-required diagnostics",
		);
	}
	if (
		config.datagramGroup !== undefined &&
		(process.env.LOAD_SCALE_H7_EVIDENCE === "1" ||
			residencyAudit() ||
			resolve(config.artifactPath).includes(".release-evidence"))
	) {
		throw new Error(
			"LOAD_SCALE_DATAGRAM_GROUP is refused for H7 evidence, residency audits and artifacts under .release-evidence/: grouped datagrams are a diagnostic scenario",
		);
	}
	let summary: RunSummary;
	try {
		const h7 = process.env.LOAD_SCALE_H7_EVIDENCE === "1";
		if (h7) {
			const failures = h7Failures(config);
			if (failures.length) throw new Error(failures.join(", "));
		}
		summary = await runOneCampaign(config);
		if (h7) summary.failures.push(...h7Failures(config));
	} catch (error) {
		const emptyGauges = aggregateGauges([]);
		const sourceIdentityProof = buildSourceIdentityProof([]);
		summary = {
			label: config.label,
			sessions: config.sessions,
			durationSec: config.durationSec,
			serverCount: config.serverCount,
			clientCount: config.clientCount,
			totalRequestedSessions: config.sessions,
			totalOkSessions: 0,
			globalSuccessRate: 0,
			fairnessGap: 1,
			peakLiveSessions: 0,
			peakStreams: 0,
			peakQueuedBytesGlobal: 0,
			peakRssMb: Number(getRssMb().toFixed(3)),
			finalRssMb: Number(getRssMb().toFixed(3)),
			serverDatagramSends: 0,
			serverDatagramsReceived: 0,
			serverDatagramsReceivedByPort: {},
			serverBidiStreamsOpened: 0,
			serverUniStreamsOpened: 0,
			serverStreamsAccepted: 0,
			serverStreamsAcceptedByPort: {},
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			sourceIdentityCount: 0,
			sourcePrefixCount: 0,
			sourceIdentityProof,
			liveSetHeldMs: 0,
			admissionShedCount: 0,
			overloadEvidence: emptyOverloadEvidence(emptyGauges),
			overloadClientSummaries: [],
			closeDurationMs: 0,
			finalGauges: emptyGauges,
			memory: (() => {
				const sample = getMemorySample();
				// The campaign died before real samples existed; never synthesize
				// passing ratios from a single reading.
				return buildMemoryTelemetry({
					coldStart: sample,
					serviceReady: sample,
					peak: sample,
					preClose: sample,
					postClose: sample,
					coldStartDiagnosticThreshold: coldStartDiagnosticThreshold(config),
					aborted: true,
				});
			})(),
			nativeOwnerTelemetry: buildNativeOwnerTelemetry([], []),
			p99HandshakeMs: null,
			p99DatagramEnqueueMs: null,
			p99StreamOpenMs: null,
			clientSummaries: [],
			failures: [error instanceof Error ? error.message : String(error)],
			reviewRequired: ["campaign aborted before memory evidence"],
		};
	}
	if (config.datagramGroup !== undefined) {
		summary.scenario = "grouped-datagrams";
		summary.datagramGroup = config.datagramGroup;
	}
	mkdirSync(dirname(config.artifactPath), { recursive: true });
	writeFileSync(
		config.artifactPath,
		JSON.stringify(buildArtifactDocument(config, summary), null, 2),
	);
	return reportedSummary(summary);
}

// Zero is a measurement. Do not publish parser placeholders as client
// observations when the process failed or the transcript could not be verified.
// Keep both raw pipes, process status and independent server observations.
export function reportedSummary(summary: RunSummary) {
	const clients = summary.clientSummaries ?? [];
	const invalid = new Set(
		clients.filter((c) => c.evidenceError).map((c) => c.clientIndex),
	);
	if (clients.length && !invalid.size) return summary;
	const source = summary.trafficAttribution;
	return {
		...summary,
		failures: [...summary.failures, "incomplete primary client statistics"],
		totalOkSessions: null,
		globalSuccessRate: null,
		fairnessGap: null,
		clientSummaries: clients.map((c) =>
			!invalid.has(c.clientIndex)
				? c
				: {
						...c,
						okSessions: null,
						sessionErrors: null,
						datagramsSent: null,
						datagramErrors: null,
						streamsOpened: null,
						loadStreamsOpened: null,
						streamErrors: null,
						successRate: null,
						skippedTicks: null,
						expiredTicks: null,
						lateSends: null,
						maxScheduleLagNs: null,
						maxSubmissionNs: null,
					},
		),
		trafficAttribution: source && {
			...source,
			clientWorkload: source.clientWorkload.map((row) =>
				invalid.has(row.clientIndex)
					? { ...row, datagrams: null, streams: null }
					: row,
			),
		},
	};
}

/**
 * A summary is promotable only when it is fully green: any failure or any
 * unresolved review-required diagnostic blocks release-evidence promotion.
 * A diagnostic scenario is never promotable.
 */
export function isPromotable(summary: {
	scenario?: string;
	failures: string[];
	reviewRequired: string[];
}): boolean {
	return (
		summary.scenario === undefined &&
		summary.failures.length === 0 &&
		summary.reviewRequired.length === 0
	);
}

export function acknowledgedReviewRequested(): boolean {
	return process.env.LOAD_SCALE_ACK_REVIEW === "1";
}

// Record provenance after sampling. Never export unrelated environment data.
function residencyHost() {
	const e = process.env;
	let isolatedTcache = false;
	let glibc: string | null = null;
	if (process.platform === "linux") {
		try {
			const startup = readFileSync("/proc/self/environ", "utf8")
				.split("\0")
				.filter((v) => v.startsWith("GLIBC_TUNABLES="));
			isolatedTcache = isDeepStrictEqual(startup, [
				"GLIBC_TUNABLES=glibc.malloc.tcache_count=0",
			]);
			if (readFileSync("/proc/self/maps", "utf8").includes("/libc.so.6")) {
				glibc =
					spawnSync("getconf", ["GNU_LIBC_VERSION"], {
						encoding: "utf8",
						timeout: 2000,
					}).stdout?.trim() || null;
			}
		} catch {
			glibc = null;
		}
	}
	return {
		platform: process.platform,
		kernel: release(),
		hostDigest: createHash("sha256").update(hostname()).digest("hex"),
		arch: process.arch,
		glibc,
		isolatedTcache,
		pid: process.pid,
		serverWorkers: e.WEBTRANSPORT_NATIVE_SERVER_WORKERS,
		tokioWorkers: e.TOKIO_WORKER_THREADS,
		batch: e.WEBTRANSPORT_DATAGRAM_BATCH,
		addonOverride: !!e.WEBTRANSPORT_NATIVE_ADDON_PATH,
	};
}

export function buildArtifactDocument(
	config: ScaleCampaignConfig,
	summary: RunSummary,
) {
	const report = reportedSummary(summary);
	return {
		createdAt: new Date().toISOString(),
		...(residencyAudit() ? { residencyHost: residencyHost() } : {}),
		bunVersion: Bun.version,
		serverReceiveRuntimeRequested:
			process.env.WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME ?? null,
		rustcVersion: rustcVersion(),
		source: sourceMetadata(),
		...(report === summary && summary.readerCounts
			? {
					readerWindow: {
						durationSec: config.durationSec,
						serverDeadlineFromAcceptMs: config.durationSec * 1000 + 5000,
					},
					readerMetrics: Object.fromEntries(
						Object.entries(summary.readerCounts).map(([port, c]) => [
							port,
							readerMetrics(
								port,
								c,
								summary.clientSummaries,
								config.durationSec,
							),
						]),
					),
				}
			: {}),
		...(process.env.LOAD_SCALE_H7_EVIDENCE === "1" ? { h7: h7Settings() } : {}),
		// Environment knobs that change what the load-client tolerates must be
		// visible in the evidence, not silently inherited from the CI job env.
		loadClientEnv: {
			probeTimeoutMs: process.env.LOAD_CLIENT_PROBE_TIMEOUT_MS ?? null,
			clientBinOverridden: CLIENT_BIN_OVERRIDE !== null,
		},
		transportPolicy: nativeTransportPolicySnapshot(),
		authoritativeRssBaseline: RSS_AUTHORITATIVE_BASELINE,
		rssBaselinePolicy: RSS_BASELINE_POLICY,
		processIsolatedRss: processIsolatedRssTelemetry(),
		promotable: isPromotable(report),
		acknowledgedReviewRequired:
			acknowledgedReviewRequested() && summary.reviewRequired.length > 0,
		config,
		summary: report,
	};
}

function datagramGroupFromEnv(): { datagramGroup?: number } {
	const raw = process.env.LOAD_SCALE_DATAGRAM_GROUP;
	if (raw === undefined || raw === "1") return {};
	if (!/^[1-9]\d?$/.test(raw) || Number(raw) > 64)
		throw new Error(
			`LOAD_SCALE_DATAGRAM_GROUP must be an integer from 1 to 64, got ${JSON.stringify(raw)}`,
		);
	return { datagramGroup: Number(raw) };
}

export function configFromEnv(): ScaleCampaignConfig {
	const launches: ClientLaunchConfig[] = (() => {
		const raw = process.env.LOAD_SCALE_CLIENT_LAUNCHES_JSON?.trim();
		if (!raw) {
			return [{ label: "local", commandPrefix: [] }];
		}
		const parsed = JSON.parse(raw) as Array<{
			label?: string;
			commandPrefix?: string[];
			urlHost?: string;
		}>;
		return parsed.map((launch, index) => ({
			label: launch.label ?? `launch-${index}`,
			commandPrefix: Array.isArray(launch.commandPrefix)
				? launch.commandPrefix
				: [],
			urlHost: launch.urlHost,
		}));
	})();
	const sessions = Number(process.env.LOAD_SCALE_SESSIONS ?? "10000");
	const clientCount = scaleGeneratorCount(
		sessions,
		launches.length,
		process.env.LOAD_SCALE_CLIENT_COUNT,
	);
	return {
		label: process.env.LOAD_SCALE_LABEL ?? "distributed-scale",
		sessions,
		durationSec: Number(process.env.LOAD_SCALE_DURATION ?? "60"),
		serverCount: Number(process.env.LOAD_SCALE_SERVER_COUNT ?? "2"),
		clientCount,
		basePort: Number(process.env.LOAD_SCALE_BASE_PORT ?? "0"),
		datagramsPerSec: Number(process.env.LOAD_SCALE_DATAGRAMS_PER_SEC ?? "200"),
		streamsPerSec: Number(process.env.LOAD_SCALE_STREAMS_PER_SEC ?? "2"),
		...datagramGroupFromEnv(),
		workloadMode: (process.env.LOAD_SCALE_WORKLOAD_MODE ??
			"probe") as ScaleWorkloadMode,
		minDeliveryRatio: Number(
			process.env.LOAD_SCALE_MIN_DELIVERY_RATIO ?? "0.95",
		),
		minSuccessRate: Number(process.env.LOAD_SCALE_MIN_SUCCESS_RATE ?? "1"),
		maxRssMb: Number(process.env.LOAD_SCALE_MAX_RSS_MB ?? "1024"),
		maxRecoveryRssRatio: Number(
			process.env.LOAD_SCALE_MAX_RECOVERY_RSS_RATIO ?? "1.25",
		),
		maxFairnessGap: Number(process.env.LOAD_SCALE_MAX_FAIRNESS_GAP ?? "0.05"),
		maxStreamErrorRate: Number(
			process.env.LOAD_SCALE_MAX_STREAM_ERROR_RATE ?? "0",
		),
		p99HandshakeMs: Number(process.env.LOAD_SCALE_P99_HANDSHAKE_MS ?? "300"),
		p99DatagramEnqueueMs: Number(
			process.env.LOAD_SCALE_P99_DATAGRAM_MS ?? "10",
		),
		p99StreamOpenMs: Number(process.env.LOAD_SCALE_P99_STREAM_OPEN_MS ?? "20"),
		minLiveSessions: Number(
			process.env.LOAD_SCALE_MIN_LIVE_SESSIONS ??
				Math.max(1, Math.floor(sessions * 0.9)).toString(),
		),
		minLiveSetHoldMs: Number(
			process.env.LOAD_SCALE_MIN_LIVE_SET_HOLD_MS ?? "1000",
		),
		minSourceIdentityCount: Number(
			process.env.LOAD_SCALE_MIN_SOURCE_IDENTITIES ??
				(sessions >= 10000 && !process.env.LOAD_SCALE_CLIENT_COUNT
					? Math.max(2, launches.length)
					: clientCount),
		),
		overloadSessionsPerServer: Number(
			process.env.LOAD_SCALE_OVERLOAD_SESSIONS_PER_SERVER ?? "32",
		),
		overloadRecoveryTimeoutMs: Number(
			process.env.LOAD_SCALE_OVERLOAD_RECOVERY_TIMEOUT_MS ?? "15000",
		),
		artifactPath: process.env.LOAD_SCALE_ARTIFACT_OUT ?? DEFAULT_ARTIFACT_PATH,
		clientTargetHost:
			process.env.LOAD_SCALE_CLIENT_TARGET_HOST ?? DEFAULT_CLIENT_TARGET_HOST,
		clientLaunches: launches.map((launch) => ({
			...launch,
			urlHost:
				launch.urlHost ??
				process.env.LOAD_SCALE_CLIENT_TARGET_HOST ??
				DEFAULT_CLIENT_TARGET_HOST,
		})),
	};
}

if (import.meta.main) {
	const config = configFromEnv();
	runScaleCampaign(config)
		.then((summary) => {
			console.log(JSON.stringify(summary, null, 2));
			if (summary.failures.length > 0) {
				process.exit(1);
			}
			if (summary.scenario) {
				console.error("diagnostic scenario, not promotable");
				process.exit(3);
			}
			if (!isPromotable(summary) && !acknowledgedReviewRequested()) {
				console.error(
					"review-required diagnostics block promotion (set LOAD_SCALE_ACK_REVIEW=1 to acknowledge for diagnostics-only runs)",
				);
				process.exit(1);
			}
		})
		.catch((error) => {
			console.error(error);
			process.exit(1);
		});
}
