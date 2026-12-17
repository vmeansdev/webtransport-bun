import { expect, test } from "bun:test";
import {
	buildMemoryTelemetry,
	nativeTransportPolicySnapshot,
} from "./distributed-scale.ts";
import { verifyWarmup } from "./verify-warmup.ts";

// The wire fixture fixes the topology and workload independently of the test host.
function campaign(sessions: number, pid: number, delta: number) {
	const sample = (rssMb: number) => ({
		rssMb,
		heapUsedMb: 1,
		externalMb: 1,
		arrayBuffersMb: 0,
	});
	const memory = buildMemoryTelemetry({
		coldStart: sample(50),
		serviceReady: sample(50 + delta),
		preClose: sample(59),
		postClose: sample(51),
		peak: sample(60),
		allocatorRelief: [],
		warmup: {
			kind: "same-process-native-server-create-close",
			serverWarmupCycles: 1,
			serversWarmed: 1,
			sameProcess: true,
			streamStackWarmed: true,
			streamWarmupSessions: 1,
			streamWarmupStreamsOpened: 1,
			datagramStackWarmed: true,
			datagramWarmupSessions: 1,
			datagramWarmupDatagramsReceived: 1,
			nativeClientPrewarmed: false,
			allocatorReliefApplied: false,
			processRestarted: false,
		},
	});
	return {
		source: { dirty: false, sha: "a".repeat(40) },
		residencyHost: {
			platform: process.platform,
			kernel: "test-kernel",
			hostDigest: "e".repeat(64),
			arch: "x64",
			pid,
			isolatedTcache: false,
			addonOverride: false,
			glibc: null,
		},
		bunVersion: "1.4.5",
		rustcVersion: "rustc 1.95.0",
		serverReceiveRuntimeRequested: null,
		loadClientEnv: { probeTimeoutMs: null, clientBinOverridden: false },
		transportPolicy: nativeTransportPolicySnapshot(),
		authoritativeRssBaseline: "service-ready",
		rssBaselinePolicy: "service-ready-authoritative-cold-start-hard-diagnostic",
		promotable: true,
		acknowledgedReviewRequired: false,
		config: {
			label: "scale",
			sessions,
			serverCount: 1,
			clientCount: 1,
			basePort: 0,
			durationSec: 10,
			streamsPerSec: 1,
			datagramsPerSec: 100,
			workloadMode: "drain-all",
			minDeliveryRatio: 0.95,
			minSuccessRate: 1,
			maxRssMb: 1024,
			maxRecoveryRssRatio: 1.25,
			maxFairnessGap: 0.05,
			maxStreamErrorRate: 0,
			p99HandshakeMs: 300,
			p99DatagramEnqueueMs: 10,
			p99StreamOpenMs: 20,
			minLiveSessions: sessions,
			minLiveSetHoldMs: 1000,
			minSourceIdentityCount: 1,
			overloadSessionsPerServer: 32,
			overloadRecoveryTimeoutMs: 15000,
			artifactPath: `scale-${pid}.json`,
		},
		summary: {
			sessions,
			durationSec: 10,
			serverCount: 1,
			clientCount: 1,
			totalRequestedSessions: sessions,
			totalOkSessions: sessions,
			globalSuccessRate: 1,
			peakLiveSessions: sessions,
			liveSetHeldMs: 1000,
			serverStreamErrors: 0,
			serverDatagramErrors: 0,
			finalGauges: {
				sessionsActive: 0,
				sessionTasksActive: 0,
				streamTasksActive: 0,
				handshakesInFlight: 0,
				streamsActive: 0,
				queuedBytesGlobal: 0,
			},
			peakRssMb: 60,
			finalRssMb: 51,
			memory,
			failures: [] as string[],
			reviewRequired: [] as string[],
			clientSummaries: [
				{
					clientIndex: 0,
					requestedSessions: sessions,
					okSessions: sessions,
					sessionErrors: 0,
					datagramErrors: 0,
					streamErrors: 0,
					datagramsSent: sessions * 1000,
					streamsOpened: sessions * 10,
					successRate: 1,
					exitCode: 0,
					exitSignal: null,
					timedOut: false,
					forceKilled: false,
					stdoutDrainTimedOut: false,
					stderrDrainTimedOut: false,
				},
			],
		},
	};
}

test("unloaded comparison uses signed recomputed medians and never promotes", () => {
	const observations = [
		campaign(4, 1, -1),
		campaign(200, 2, 4),
		campaign(200, 3, -2),
		campaign(200, 4, 0),
	];
	const report = verifyWarmup(observations);
	expect(report.eligibleForPromotion, "comparison cannot promote").toBe(false);
	expect(report.observations, "retain signed sample deltas").toEqual([
		{ sessions: 4, coldToServiceReadyDeltaMb: -1 },
		{ sessions: 200, coldToServiceReadyDeltaMb: 4 },
		{ sessions: 200, coldToServiceReadyDeltaMb: -2 },
		{ sessions: 200, coldToServiceReadyDeltaMb: 0 },
	]);
	expect(
		() => verifyWarmup([campaign(4, 1, -1), campaign(200, 2, 0.001)]),
		"reject excess median spread",
	).toThrow("scales with campaign size");
	expect(
		() => verifyWarmup([campaign(4, 1, 1)]),
		"require both warmup lanes",
	).toThrow("warmup");
	expect(
		() =>
			verifyWarmup([campaign(4, 1, 1), campaign(200, 2, 1), campaign(8, 3, 1)]),
		"reject extra lane",
	).toThrow("expected only 4 and 200");
});

test("unloaded comparison rejects inconsistent evidence", () => {
	type Edit = (a: ReturnType<typeof campaign>) => void;
	const cases: [string, Edit, string][] = [
		[
			"leaked tasks",
			(a) => {
				a.summary.finalGauges.streamTasksActive = 1;
			},
			"incomplete campaign cleanup",
		],
		[
			"silent workload",
			(a) => {
				for (const child of a.summary.clientSummaries) child.datagramsSent = 0;
			},
			"unsuccessful client",
		],
		[
			"dirty build",
			(a) => {
				a.source.dirty = true;
			},
			"clean full revision",
		],
		[
			"short sha",
			(a) => {
				a.source.sha = "a".repeat(8);
			},
			"clean full revision",
		],
		[
			"unverified host",
			(a) => {
				a.residencyHost.hostDigest = "e";
			},
			"host identity",
		],
		[
			"absent kernel",
			(a) => {
				a.residencyHost.kernel = "";
			},
			"host identity",
		],
		[
			"duplicate process",
			(a) => {
				a.residencyHost.pid = 1;
			},
			"duplicate process",
		],
		[
			"missing runtime",
			(a) => {
				a.bunVersion = "";
			},
			"missing runtime",
		],
		[
			"different revision",
			(a) => {
				a.source.sha = "b".repeat(40);
			},
			"mismatched",
		],
		[
			"different host",
			(a) => {
				a.residencyHost.hostDigest = "c".repeat(64);
			},
			"mismatched",
		],
		[
			"different kernel",
			(a) => {
				a.residencyHost.kernel = "other";
			},
			"mismatched",
		],
		[
			"different Bun",
			(a) => {
				a.bunVersion = "1.3.14";
			},
			"mismatched",
		],
		[
			"different Rust",
			(a) => {
				a.rustcVersion = "rustc 1.94.0";
			},
			"mismatched",
		],
		[
			"different traffic",
			(a) => {
				a.config.datagramsPerSec++;
			},
			"mismatched",
		],
		[
			"different policy",
			(a) => {
				a.transportPolicy.revision = "other";
			},
			"mismatched",
		],
		[
			"failed campaign",
			(a) => {
				a.summary.failures.push("error");
			},
			"unsuccessful campaign",
		],
		[
			"pending review",
			(a) => {
				a.summary.reviewRequired.push("review");
			},
			"unsuccessful campaign",
		],
		[
			"incomplete sessions",
			(a) => {
				a.summary.totalOkSessions--;
			},
			"session totals",
		],
		[
			"child crash",
			(a) => {
				for (const child of a.summary.clientSummaries) child.exitCode = 101;
			},
			"unsuccessful client",
		],
		[
			"process restart",
			(a) => {
				Object.assign(a.summary.memory.warmup, { processRestarted: true });
			},
			"warmup lifecycle",
		],
		[
			"loaded warmup",
			(a) => {
				a.summary.memory.warmup.streamWarmupSessions = 200;
			},
			"warmup workload",
		],
		[
			"missing datagram",
			(a) => {
				a.summary.memory.warmup.datagramWarmupDatagramsReceived = 0;
			},
			"warmup workload",
		],
		[
			"zero baseline",
			(a) => {
				a.summary.memory.serviceReady.rssMb = 0;
			},
			"missing comparator",
		],
		[
			"forged delta",
			(a) => {
				a.summary.memory.coldToServiceReadyDeltaMb = 0;
			},
			"inconsistent memory",
		],
		[
			"wrong metric",
			(a) => {
				a.summary.memory.chargedMetric = "phys-footprint";
			},
			"inconsistent memory",
		],
		[
			"peak disagreement",
			(a) => {
				a.summary.peakRssMb = 59;
			},
			"memory observations",
		],
	];
	for (const [label, edit, reason] of cases) {
		const large = campaign(200, 2, 1);
		edit(large);
		expect(() => verifyWarmup([campaign(4, 1, 1), large]), label).toThrow(
			reason,
		);
	}
});

test("unloaded comparison reconciles Linux rollups on any verifier host", () => {
	function linux(sessions: number) {
		const a = campaign(sessions, sessions, 1);
		a.residencyHost.platform = "linux";
		const m = a.summary.memory;
		let time = 100;
		for (const phase of [
			m.coldStart,
			m.serviceReady,
			m.preClose,
			m.postClose,
		]) {
			phase.physFootprintMb = phase.rssMb;
			phase.linuxRollup = {
				rss: phase.rssMb * 1024 + 5,
				lazyFree: 5,
				atMs: time++,
				anonymous: 6000,
				sharedClean: 12,
				privateClean: 10,
			};
		}
		m.chargedMetric = "smaps-lazyfree";
		m.coldStartDiagnostic.capMb = 13.1;
		return a;
	}
	const tiny = linux(4),
		large = linux(200);
	expect(
		verifyWarmup([tiny, large]).observations,
		"Linux paired rollups",
	).toHaveLength(2);
	const fallback = campaign(4, 4, 1);
	fallback.residencyHost.platform = "linux";
	fallback.summary.memory.coldStartDiagnostic.capMb = 13.1;
	expect(
		() => verifyWarmup([fallback, large]),
		"different charge sources",
	).toThrow("mismatched");
	const raw = large.summary.memory.serviceReady.linuxRollup;
	if (!raw) throw new Error("Linux test sample missing");
	raw.lazyFree++;
	expect(() => verifyWarmup([tiny, large]), "rollup charge mismatch").toThrow(
		"inconsistent Linux charged sample",
	);
	raw.lazyFree--;
	raw.atMs = 100;
	expect(
		() => verifyWarmup([tiny, large]),
		"rollup timestamp collision",
	).toThrow("inconsistent Linux charged sample");
});
