#!/usr/bin/env bun
import { readFileSync } from "node:fs";
import { isDeepStrictEqual as equal } from "node:util";
import {
	assertWarmupNotLoaded,
	type buildArtifactDocument,
	buildMainClientPlans,
	evaluateWorkloadEvidence,
	buildMemoryTelemetry,
	chargedMb,
	coldResidencyDeltaCapMb,
	validateScaleCampaignConfig,
} from "./distributed-scale.ts";
import { checkPrimary } from "./client-transcript.ts";
import { partition } from "./linux-residency.ts";
import { portLatency } from "./scale-latency.ts";

type Artifact = ReturnType<typeof buildArtifactDocument>;
function requireEvidence(ok: unknown, message: string): asserts ok {
	if (!ok) throw new Error(message);
}
export function validateWarmupWorkload(
	c: Pick<Artifact["config"], "workloadMode" | "minDeliveryRatio">,
) {
	requireEvidence(
		["probe", "drain-all", "single-reader"].includes(c.workloadMode) &&
			Number.isFinite(c.minDeliveryRatio) &&
			c.minDeliveryRatio >= 0.95 &&
			c.minDeliveryRatio <= 1,
		"unsupported warmup workload",
	);
}
function text(value: unknown) {
	return typeof value === "string" && value.trim().length > 0;
}

function checkCampaign(a: Artifact) {
	const { config: c, summary: s } = a;
	requireEvidence(
		validateScaleCampaignConfig(c).length === 0 &&
			c.clientCount <= c.sessions &&
			c.serverCount <= c.clientCount &&
			c.minLiveSessions <= c.sessions &&
			c.maxRecoveryRssRatio <= 1.25 &&
			c.maxRssMb <= 1024 &&
			c.p99HandshakeMs <= 300 &&
			c.p99DatagramEnqueueMs <= 10 &&
			c.p99StreamOpenMs <= 20 &&
			c.maxStreamErrorRate === 0 &&
			c.minSuccessRate === 1,
		"invalid comparison configuration",
	);
	requireEvidence(
		a.promotable === true &&
			a.acknowledgedReviewRequired === false &&
			equal(s.failures, []) &&
			equal(s.reviewRequired, []),
		"unsuccessful campaign",
	);
	requireEvidence(
		s.sessions === c.sessions &&
			s.totalRequestedSessions === c.sessions &&
			s.totalOkSessions === c.sessions &&
			s.globalSuccessRate === 1 &&
			s.clientCount === c.clientCount &&
			s.serverCount === c.serverCount &&
			s.durationSec === c.durationSec &&
			Number.isSafeInteger(s.peakLiveSessions) &&
			s.peakLiveSessions >= c.minLiveSessions &&
			s.peakLiveSessions <= c.sessions,
		"session totals disagree",
	);
	requireEvidence(
		s.liveSetHeldMs >= c.minLiveSetHoldMs &&
			Number.isSafeInteger(s.liveSetHeldMs) &&
			s.serverStreamErrors === 0 &&
			s.serverDatagramErrors === 0 &&
			[
				s.finalGauges.sessionsActive,
				s.finalGauges.sessionTasksActive,
				s.finalGauges.streamTasksActive,
				s.finalGauges.handshakesInFlight,
				s.finalGauges.streamsActive,
				s.finalGauges.queuedBytesGlobal,
			].every((x) => x === 0),
		"incomplete campaign cleanup or live set",
	);
	validateWarmupWorkload(c);
	const endpoints = s.serverEndpoints;
	requireEvidence(
		Array.isArray(endpoints) &&
			endpoints.length === c.serverCount &&
			endpoints.every(
				(e, i) =>
					text(e.host) &&
					Number.isSafeInteger(e.port) &&
					e.port > 0 &&
					e.port <= 65535 &&
					(c.basePort === 0 || e.port === c.basePort + i),
			) &&
			new Set(endpoints.map((e) => e.port)).size === endpoints.length,
		"invalid server endpoints",
	);
	const plans = buildMainClientPlans(c);
	requireEvidence(
		Array.isArray(s.clientSummaries) &&
			s.clientSummaries.length === plans.length,
		"missing client observations",
	);
	for (const plan of plans) {
		const client = s.clientSummaries.find(
			(x) => x.clientIndex === plan.clientIndex,
		);

		requireEvidence(
			client &&
				!client.evidenceError &&
				client.exitCode === 0 &&
				client.exitSignal === null &&
				client.timedOut === false &&
				client.forceKilled === false &&
				client.stdoutDrainTimedOut === false &&
				client.stderrDrainTimedOut === false &&
				client.requestedSessions === plan.requestedSessions &&
				client.okSessions === plan.requestedSessions &&
				client.sessionErrors === 0 &&
				client.successRate === 1 &&
				client.datagramErrors === 0 &&
				client.streamErrors === 0 &&
				Number.isSafeInteger(client.datagramsSent) &&
				(client.datagramsSent ?? -1) >= (c.datagramsPerSec > 0 ? 1 : 0) &&
				Number.isSafeInteger(client.streamsOpened) &&
				(client.streamsOpened ?? -1) >= (c.streamsPerSec > 0 ? 1 : 0),
			"unsuccessful client observation",
		);
		const endpoint = endpoints[plan.serverIndex];
		requireEvidence(
			client && endpoint && client.serverPort === endpoint.port,
			"client endpoint mismatch",
		);
		const targetHost = plan.launch.urlHost?.trim() || "127.0.0.1";
		checkPrimary(client, {
			url: `https://${targetHost}:${endpoint.port}`,
			sessions: plan.requestedSessions,
			duration: c.durationSec,
			dg: c.datagramsPerSec,
			st: c.streamsPerSec,
			maxErr: 0,
			skipProbes: c.workloadMode !== "probe",
			reader: c.workloadMode === "single-reader",
		});
		const datagrams =
			client.datagramsSent -
			(c.workloadMode === "probe" ? client.okSessions : 0);
		const streams = client.loadStreamsOpened;
		for (const [actual, rate] of [
			[datagrams, c.datagramsPerSec],
			[streams, c.streamsPerSec],
		] as const) {
			const expected = plan.requestedSessions * c.durationSec * rate;
			requireEvidence(
				Number.isSafeInteger(expected) &&
					expected >= 0 &&
					typeof actual === "number" &&
					Number.isSafeInteger(actual) &&
					actual >= 0 &&
					actual >= Math.ceil(expected * c.minDeliveryRatio),
				"insufficient scheduled workload",
			);
		}
	}
	const counts = [
		s.serverDatagramSends,
		s.serverDatagramsReceived,
		s.serverBidiStreamsOpened,
		s.serverUniStreamsOpened,
		s.serverStreamsAccepted,
	];
	const ports = endpoints.map((endpoint) => endpoint.port);
	const validPortCounts = (
		values: Record<string, number>,
		total: number,
		active: boolean,
	) =>
		values != null &&
		typeof values === "object" &&
		(active
			? equal(Object.keys(values).sort(), ports.map(String).sort())
			: Object.keys(values).every((port) =>
					ports.map(String).includes(port),
				)) &&
		Object.values(values).every((n) => Number.isSafeInteger(n) && n >= 0) &&
		Number.isSafeInteger(Object.values(values).reduce((a, b) => a + b, 0)) &&
		Object.values(values).reduce((a, b) => a + b, 0) === total;
	requireEvidence(
		counts.every((n) => Number.isSafeInteger(n) && n >= 0) &&
			validPortCounts(
				s.serverDatagramsReceivedByPort,
				s.serverDatagramsReceived,
				c.datagramsPerSec > 0,
			) &&
			validPortCounts(
				s.serverStreamsAcceptedByPort,
				s.serverStreamsAccepted,
				c.streamsPerSec > 0,
			),
		"invalid server traffic accounting",
	);
	const workloadFailures = evaluateWorkloadEvidence({
		...s,
		workloadMode: c.workloadMode,
		datagramsPerSec: c.datagramsPerSec,
		streamsPerSec: c.streamsPerSec,
		minDeliveryRatio: c.minDeliveryRatio,
	});
	requireEvidence(
		workloadFailures.length === 0,
		c.workloadMode === "single-reader"
			? "invalid reader workload evidence"
			: "invalid workload evidence",
	);
	const snapshots = s.latencySnapshotsByPort;
	requireEvidence(
		Array.isArray(snapshots) &&
			snapshots.length === ports.length &&
			snapshots.every(
				(snapshot) =>
					snapshot &&
					ports.includes(snapshot.port) &&
					["handshake", "datagramEnqueue", "streamOpen"].every((key) =>
						Object.hasOwn(snapshot, key),
					),
			) &&
			new Set(snapshots.map((snapshot) => snapshot.port)).size === ports.length,
		"invalid latency snapshots",
	);
	for (const [key, scalar, limit, required] of [
		["handshake", s.p99HandshakeMs, c.p99HandshakeMs, true],
		[
			"datagramEnqueue",
			s.p99DatagramEnqueueMs,
			c.p99DatagramEnqueueMs,
			c.datagramsPerSec > 0,
		],
		["streamOpen", s.p99StreamOpenMs, c.p99StreamOpenMs, c.streamsPerSec > 0],
	] as const) {
		const replay = portLatency(
			ports,
			ports.map(
				(port) => snapshots.find((snapshot) => snapshot.port === port)?.[key],
			),
		);
		requireEvidence(
			equal(s.latencyByPort?.[key], replay.evidence) &&
				scalar === replay.worst &&
				replay.evidence.every((entry) =>
					["observed", "absent", "empty"].includes(entry.status),
				) &&
				(!required || replay.worst !== null) &&
				(replay.worst === null || replay.worst <= limit),
			"invalid latency evidence",
		);
	}
	const w = s.memory.warmup;
	requireEvidence(
		w.kind === "same-process-native-server-create-close" &&
			w.sameProcess === true &&
			w.processRestarted === false &&
			w.nativeClientPrewarmed === false &&
			w.serverWarmupCycles === 1 &&
			w.serversWarmed === c.serverCount,
		"invalid warmup lifecycle",
	);
	for (const [rate, active, count, observed] of [
		[
			c.streamsPerSec,
			w.streamStackWarmed,
			w.streamWarmupSessions,
			w.streamWarmupStreamsOpened,
		],
		[
			c.datagramsPerSec,
			w.datagramStackWarmed,
			w.datagramWarmupSessions,
			w.datagramWarmupDatagramsReceived,
		],
	] as const) {
		requireEvidence(
			active === rate > 0 &&
				count === (active ? c.serverCount : 0) &&
				Number.isSafeInteger(observed) &&
				(active ? observed >= c.serverCount : observed === 0),
			"invalid warmup workload",
		);
	}
}

function checkMemory(a: Artifact, platform: NodeJS.Platform) {
	const { config: c, summary: s } = a;
	const m = s.memory;
	const {
		coldStart,
		serviceReady,
		preClose,
		postClose,
		peak,
		warmup,
		allocatorRelief,
	} = m;
	const phases = [coldStart, serviceReady, preClose, postClose];
	let previous = 0;
	for (const phase of phases) {
		requireEvidence(
			phase.rssMb > 0 && chargedMb(phase) > 0,
			"missing comparator reading",
		);
		if (
			phase.linuxRollup ||
			(platform === "linux" && phase.physFootprintMb != null)
		) {
			const raw = phase.linuxRollup;
			const parts = partition(raw);
			requireEvidence(
				platform === "linux" &&
					raw &&
					parts &&
					raw.atMs > previous &&
					Number((parts.charged / 1024).toFixed(3)) === phase.physFootprintMb,
				"inconsistent Linux charged sample",
			);
			previous = raw.atMs;
		}
	}
	requireEvidence(Array.isArray(allocatorRelief), "missing relief records");
	const expected = buildMemoryTelemetry({
		coldStart,
		serviceReady,
		preClose,
		postClose,
		peak,
		warmup,
		allocatorRelief,
		coldStartDiagnosticThreshold: c.maxRecoveryRssRatio,
	});
	// Rebuild using the recorded OS even when verification runs elsewhere.
	const cap = coldResidencyDeltaCapMb(platform);
	requireEvidence(
		expected.coldStartDiagnostic.deltaMb != null &&
			expected.coldStartDiagnostic.deltaMb <= cap &&
			chargedMb(postClose) <= chargedMb(serviceReady) * c.maxRecoveryRssRatio &&
			peak.rssMb === s.peakRssMb &&
			peak.rssMb >= Math.max(coldStart.rssMb, serviceReady.rssMb) &&
			peak.rssMb <= c.maxRssMb &&
			postClose.rssMb === s.finalRssMb,
		"memory observations exceed limits or disagree",
	);
	expected.chargedMetric =
		coldStart.physFootprintMb == null
			? "rss-fallback"
			: platform === "linux"
				? "smaps-lazyfree"
				: "phys-footprint";
	expected.coldStartDiagnostic = {
		...expected.coldStartDiagnostic,
		capMb: cap,
		status: "pass",
		reason:
			"cold-start residency delta stayed within the pre-registered platform-floor cap",
	};
	requireEvidence(equal(m, expected), "inconsistent memory evidence");
	return expected.coldToServiceReadyDeltaMb;
}

// Compare only the unloaded baseline. This never approves an artifact for release.
export function verifyWarmup(artifacts: unknown[]) {
	const processes = new Set<number>();
	let reference: unknown;
	const observations = artifacts.map((input) => {
		const a = input as Artifact;
		const { source, residencyHost: h, config: c } = a;
		requireEvidence(
			source.dirty === false &&
				typeof source.sha === "string" &&
				/^[a-f0-9]{40}$/.test(source.sha),
			"clean full revision required",
		);
		requireEvidence(
			h &&
				typeof h.hostDigest === "string" &&
				/^[a-f0-9]{64}$/.test(h.hostDigest) &&
				text(h.kernel) &&
				text(h.platform) &&
				text(h.arch) &&
				Number.isSafeInteger(h.pid) &&
				h.pid > 0 &&
				typeof h.isolatedTcache === "boolean" &&
				h.addonOverride === false &&
				(h.glibc === null || text(h.glibc)),
			"missing or unverified host identity",
		);
		requireEvidence(!processes.has(h.pid), "duplicate process");
		processes.add(h.pid);
		requireEvidence(
			text(a.bunVersion) &&
				text(a.rustcVersion) &&
				a.authoritativeRssBaseline === "service-ready" &&
				a.rssBaselinePolicy ===
					"service-ready-authoritative-cold-start-hard-diagnostic" &&
				a.loadClientEnv.clientBinOverridden === false &&
				text(a.transportPolicy.revision) &&
				text(a.transportPolicy.datagramChannelPolicy) &&
				[
					a.transportPolicy.streamReceiveWindowBytes,
					a.transportPolicy.receiveWindowBytes,
					a.transportPolicy.sendWindowBytes,
					a.transportPolicy.datagramSendBufferBytes,
					a.transportPolicy.datagramReceiveBufferBytes,
					a.transportPolicy.maxDatagramSizeBytes,
					a.transportPolicy.datagramChannelCapacity,
				].every((x) => Number.isSafeInteger(x) && x > 0) &&
				(a.loadClientEnv.probeTimeoutMs === null ||
					text(a.loadClientEnv.probeTimeoutMs)) &&
				(a.serverReceiveRuntimeRequested === null ||
					text(a.serverReceiveRuntimeRequested)),
			"missing runtime or baseline policy",
		);
		requireEvidence(
			c.sessions === 4 || c.sessions === 200,
			"expected only 4 and 200 session lanes",
		);
		checkCampaign(a);
		const coldToServiceReadyDeltaMb = checkMemory(a, h.platform);
		const { pid, ...host } = h;
		const {
			label,
			sessions,
			artifactPath,
			basePort,
			minLiveSessions,
			...config
		} = c;
		const method = {
			host,
			config,
			sha: source.sha,
			bun: a.bunVersion,
			rust: a.rustcVersion,
			receiver: a.serverReceiveRuntimeRequested,
			client: a.loadClientEnv,
			policy: a.transportPolicy,
			metric: a.summary.memory.chargedMetric,
			h7: a.h7,
		};
		if (reference !== undefined)
			requireEvidence(
				equal(reference, method),
				"mismatched comparison methodology",
			);
		reference = method;
		return { sessions, coldToServiceReadyDeltaMb };
	});
	const failures = assertWarmupNotLoaded(observations);
	requireEvidence(!failures.length, failures.join("\n"));
	return {
		comparison: "unloaded-warmup",
		observations,
		eligibleForPromotion: false,
	};
}
if (import.meta.main) {
	const files = process.argv.slice(2);
	console.log(
		JSON.stringify(
			verifyWarmup(files.map((path) => JSON.parse(readFileSync(path, "utf8")))),
			null,
			2,
		),
	);
}
