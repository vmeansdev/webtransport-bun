import { expect, test } from "bun:test";
import { coldResidencyDeltaCapMb, isPromotable } from "./distributed-scale.ts";
import {
	type Campaign,
	fingerprint,
	freezeLimits,
	matchesProfile,
	recoveryWithinBudget,
	withinLimits,
	workloadFailures,
} from "./scale-residency.ts";
import { assess, proposal } from "./scale-residency-report.ts";

function point(atMs: number, rss: number, anonymous: number) {
	return {
		atMs,
		rss,
		anonymous,
		lazyFree: 0,
		sharedClean: 0,
		privateClean: rss - anonymous,
	};
}
function sample(t: number, mb: number, anon: number) {
	return {
		linuxRollup: point(t, mb * 1024, anon * 1024),
		physFootprintMb: mb,
		heapUsedMb: 2,
		rssMb: mb,
		externalMb: 1,
		arrayBuffersMb: 0,
	};
}
function fixture(pid = 1, t = 0): Campaign {
	const idle = {
		sessionsActive: 0,
		sessionTasksActive: 0,
		streamTasksActive: 0,
		handshakesInFlight: 0,
		streamsActive: 0,
		queuedBytesGlobal: 0,
	};
	const steady = { ...idle, sessionsActive: 10000, streamTasksActive: 50000 };
	const ready = sample(t + 2, 64, 16);
	return {
		source: { dirty: false, sha: "a".repeat(40) },
		bunVersion: "1.4.5",
		rustcVersion: "rustc 1.95.0 (test)",
		loadClientEnv: { probeTimeoutMs: null, clientBinOverridden: false },
		transportPolicy: {
			revision: "native-h1a-flow-control-h1b-datagram-rx256k-tx64k",
		},
		serverReceiveRuntimeRequested: "dedicated",
		authoritativeRssBaseline: "service-ready",
		promotable: false,
		acknowledgedReviewRequired: false,
		residencyHost: {
			platform: "linux",
			arch: "x64",
			glibc: "glibc 2.44",
			pid,
			isolatedTcache: true,
			serverWorkers: "6",
			tokioWorkers: "2",
			batch: "64",
			addonOverride: false,
		},
		config: {
			...fingerprint,
			artifactPath: "test",
			clientLaunches: Array.from({ length: 10 }, (_, i) => ({
				label: i === 2 ? "mac" : "linux",
				urlHost: "192.168.1.1",
			})),
		},
		summary: {
			sessions: 10000,
			serverCount: 2,
			clientCount: 10,
			durationSec: 60,
			rampMs: 16000,
			sourceIdentityCount: 2,
			sourceIdentityProof: {
				kind: "server-observed-peer-ip",
				environment: "external-observed",
				sourceIdentityCount: 2,
				identities: ["192.168.1.1", "192.168.1.2"],
			},
			failures: [],
			reviewRequired: [
				"cold-start residency delta requires review: delta=20.00MB cap=13.1MB (informational ratio=1.333)",
			],
			totalRequestedSessions: 10000,
			totalOkSessions: 10000,
			globalSuccessRate: 1,
			peakLiveSessions: 10000,
			liveSetHeldMs: 60000,
			fairnessGap: 0,
			p99HandshakeMs: 300,
			p99DatagramEnqueueMs: 10,
			p99StreamOpenMs: 20,
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			serverDatagramSends: 10000,
			serverBidiStreamsOpened: 20000,
			serverUniStreamsOpened: 10000,
			serverStreamsAccepted: 40000,
			clientSummaries: Array.from({ length: 10 }, (_, i) => ({
				clientIndex: i,
				serverPort: 8000 + (i % 2),
				requestedSessions: 1000,
				okSessions: 1000,
				successRate: 1,
				sessionErrors: 0,
				streamErrors: 0,
				datagramErrors: 0,
				exitCode: 0,
				exitSignal: null,
				timedOut: false,
				forceKilled: false,
				stdoutDrainTimedOut: false,
				stderrDrainTimedOut: false,
				skippedTicks: 0,
				datagramsSent: 12001000,
				streamsOpened: 124000,
				loadStreamsOpened: 120000,
			})),
			serverDatagramsReceivedByPort: { 8000: 57005000, 8001: 57005000 },
			serverDatagramsReceived: 114010000,
			overloadEvidence: {
				attemptedSessions: 64,
				acceptedSessions: 0,
				rejectedSessions: 64,
				recoveredGauges: steady,
				postOverloadGauges: steady,
				steadyStateBeforeOverload: steady,
				recoveryDurationMs: 1,
				limitExceededDelta: 64,
				rateLimitedDelta: 0,
				admissionShedCount: 64,
			},
			finalGauges: idle,
			nativeOwnerTelemetry: {
				postClose: {
					available: true,
					sessionRegistryEntries: 0,
					trackedTasks: 0,
					rateLimitEntries: 0,
					bidiHandlesLive: 0,
					uniSendHandlesLive: 0,
					uniRecvHandlesLive: 0,
				},
			},
			peakRssMb: 1024,
			memory: {
				coldStart: sample(t + 1, 60, 15),
				serviceReady: ready,
				recoveryBaseline: ready,
				peak: { rssMb: 1024 },
				preClose: sample(t + 3, 110, 60),
				postClose: sample(t + 4, 80, 27),
				coldStartDiagnostic: {
					capMb: 13.1,
					threshold: 1.25,
					deltaMb: 20,
					status: "review-required",
				},
				chargedMetric: "smaps-lazyfree",
				warmup: {
					kind: "same-process-native-server-create-close",
					streamStackWarmed: true,
					datagramStackWarmed: true,
					streamWarmupStreamsOpened: 2,
					datagramWarmupDatagramsReceived: 2,
					serverWarmupCycles: 1,
					serversWarmed: 2,
					streamWarmupSessions: 2,
					datagramWarmupSessions: 2,
					processRestarted: false,
					sameProcess: true,
					nativeClientPrewarmed: false,
				},
			},
		},
	} as unknown as Campaign;
}
test("a shadow proposal preserves the Linux diagnostic and cannot clear review", () => {
	const a = fixture();
	expect(workloadFailures(a)).toEqual([]);
	expect(coldResidencyDeltaCapMb("linux")).toBe(13.1);
	expect(proposal([a, fixture(2), fixture(3)])).toEqual({
		clean: 8192,
		residual: 12288,
	});
	expect(assess(a).eligibleForPromotion).toBe(false);
	expect(isPromotable(a.summary)).toBe(false);
	expect(() => proposal([a, a, fixture(3)])).toThrow("independent");
	a.promotable = true;
	expect(workloadFailures(a)).toContain("legacy");
});
test("reject mislabeled workloads, source identities and allocator controls", () => {
	for (const patch of [
		{ sessions: 20 },
		{ durationSec: 10 },
		{ minDeliveryRatio: 0.94 },
		{ maxRssMb: 1025 },
		{ maxRecoveryRssRatio: 1.26 },
		{ workloadMode: "drain-all" },
		{ datagramsPerSec: 199 },
		{ streamsPerSec: 1 },
	]) {
		const a = fixture();
		Object.assign(a.config, patch);
		expect(matchesProfile(a)).toBe(false);
	}
	for (const patch of [
		{ isolatedTcache: false },
		{ arch: "arm64" },
		{ glibc: "glibc 2.43" },
		{ addonOverride: true },
		{ serverWorkers: "2" },
	]) {
		const a = fixture();
		if (!a.residencyHost) throw new Error("host fixture");
		Object.assign(a.residencyHost, patch);
		expect(matchesProfile(a)).toBe(false);
	}
	const a = fixture();
	a.summary.sourceIdentityProof.identities[0] = "127.0.0.1";
	expect(matchesProfile(a)).toBe(false);
});
test("hard failures cannot be erased by reporting an empty failure list", () => {
	const a = fixture(),
		s = a.summary;
	s.peakRssMb = s.memory.peak.rssMb = 1024.001;
	s.finalGauges.queuedBytesGlobal = 1;
	const client = s.clientSummaries[0];
	if (!client) throw new Error("client fixture");
	client.datagramsSent -= 600001;
	client.skippedTicks = 600001;
	s.serverDatagramsReceivedByPort[8001] = 57004999;
	s.serverDatagramsReceived--;
	s.overloadEvidence.acceptedSessions = 1;
	s.p99HandshakeMs = 301;
	a.acknowledgedReviewRequired = true;
	for (const issue of [
		"gate",
		"offer",
		"delivery",
		"overload",
		"service",
		"owners",
		"peak",
	])
		expect(workloadFailures(a)).toContain(issue);
	expect(() => proposal([a, fixture(2), fixture(3)])).toThrow("passing");
});
test("round each component up once and reject excessive spread or cancellation", () => {
	const x = { clean: 1024, residual: 1 };
	expect(freezeLimits([x, x, { clean: 3072, residual: 1025 }])).toEqual({
		clean: 3072,
		residual: 2048,
	});
	expect(() => freezeLimits([x, x, { clean: 3073, residual: 1 }])).toThrow(
		"spread",
	);
	expect(() => freezeLimits([x, x])).toThrow("three");
	expect(() => freezeLimits([x, x, { clean: 1, residual: NaN }])).toThrow(
		"invalid",
	);
	const cold = point(1, 10000, 5000);
	expect(withinLimits(cold, point(2, 11025, 5001), x)).toBe(true);
	expect(withinLimits(cold, point(2, 10000, 5002), x)).toBe(false);
	expect(withinLimits(cold, point(2, 10000, 3975), x)).toBe(false);
	expect(withinLimits(undefined, cold, x)).toBe(false);
});
test("preserve exact recovery boundary and first reference across cycles", () => {
	const ready = point(1, 10000, 1000);
	expect(recoveryWithinBudget(ready, point(2, 12500, 1000))).toBe(true);
	expect(recoveryWithinBudget(ready, point(2, 12501, 1000))).toBe(false);
	const a = fixture(),
		b = fixture(1, 10);
	const limits = { clean: 8192, residual: 12288 };
	expect(assess(b, a, limits).failures).toEqual([]);
	b.summary.memory.postClose = sample(14, 85, 32);
	b.summary.memory.serviceReady = b.summary.memory.recoveryBaseline = sample(
		12,
		72,
		24,
	);
	const result = assess(b, a, limits);
	expect(result.failures).toContain("fixed recovery");
	expect(result.failures).toContain("components");
	expect(result.failures).toContain("accumulation");
	expect(result.failures).not.toContain("recovery");
	expect(assess(fixture(2, 20), a).failures).toContain("continuity");
});

test("the sampled RSS peak must include both initial comparator readings", () => {
	const a = fixture();
	const m = a.summary.memory;
	a.summary.peakRssMb = m.peak.rssMb = 64;
	expect(workloadFailures(a)).toEqual([]);
	a.summary.peakRssMb = m.peak.rssMb = 63.999;
	expect(workloadFailures(a)).toContain("peak");
	// Cold may have higher raw RSS even with a smaller charge due to LazyFree.
	m.coldStart.rssMb = 65;
	m.coldStart.linuxRollup = {
		...point(1, 65 * 1024, 20 * 1024),
		lazyFree: 5 * 1024,
	};
	a.summary.peakRssMb = m.peak.rssMb = 64;
	expect(workloadFailures(a)).toContain("peak");
	a.summary.peakRssMb = m.peak.rssMb = 65;
	expect(workloadFailures(a)).toEqual([]);
});

test("overload needs a full baseline independently of periodic session samples", () => {
	const a = fixture();
	a.summary.peakLiveSessions = 9000;
	expect(workloadFailures(a)).toEqual([]);
	const o = a.summary.overloadEvidence;
	const below = {
		...o.steadyStateBeforeOverload,
		sessionsActive: 9999,
		streamTasksActive: 49995,
	};
	o.steadyStateBeforeOverload = below;
	o.recoveredGauges = below;
	o.postOverloadGauges = below;
	expect(workloadFailures(a)).toContain("overload");
});
