import { expect, test } from "bun:test";
import { checkPrimary } from "./client-transcript.ts";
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
function transcript(port: number, refused: boolean) {
	const n = refused ? 0 : 1000;
	return `load-client: arrival=uniform tick_hz=64 latency_stamp=false
load-client: mode=load url=https://192.168.1.1:${port} sessions=${refused ? 32 : 1000} duration=${refused ? 5 : 60}s datagrams/s=${refused ? 0 : 200} streams/s=${refused ? 0 : 2} payload_bytes=0 hold_ms=1000 skip_probes=${refused} budgets(session=${refused ? 32 : 0}, datagram=0, stream=0)
load-client: summary {"mode":"load","requiredOperationClasses":["datagram-echo","uni-echo","bidi-echo","stream-reset","stop-sending"],"observedOperationCounts":{"datagram-echo":${n},"uni-echo":${n},"bidi-echo":${n},"stream-reset":${n},"stop-sending":${n}},"observedReconnects":0,"datagramsReceived":0,"datagramBytesSent":0,"datagramBytesReceived":0}
load-client: sessions ok=${n} err=${refused ? 32 : 0}
load-client: skipped ticks=0
load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0
load-client: datagrams sent=${refused ? 0 : 12001000} err=0
load-client: datagrams received=0 bytes tx=0 rx=0
load-client: streams opened=${refused ? 0 : 124000} err=0
load-client: load streams opened=${refused ? 0 : 120000}
load-client: ${refused ? "FAIL (errors present or no successful sessions)" : "PASS"}
`;
}
const refusal =
	"load-client: session connect failed: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)\n";
function latencyPair(p99Ms: number) {
	return [8000, 8001].map((port) => ({
		port,
		status: "observed",
		count: 5000,
		overflow: 0,
		p50Ms: 1,
		p95Ms: 1,
		p99Ms,
		p999Ms: p99Ms,
	}));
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
		bunVersion: "1.5.0",
		rustcVersion: "rustc 1.100.1 (test)",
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
			sourcePrefixCount: 1,
			sourceIdentityProof: {
				sourcePrefixCount: 1,
				prefixes: ["192.168.1.0/24"],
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
			serverStreamsAcceptedByPort: { 8000: 20000, 8001: 20000 },
			latencyByPort: {
				handshake: latencyPair(300),
				datagramEnqueue: latencyPair(10),
				streamOpen: latencyPair(20),
			},
			trafficAttribution: {
				serverLatencyScope: "campaign-including-setup",
				clientWorkload: Array.from({ length: 10 }, (_, i) => ({
					clientIndex: i,
					port: 8000 + (i % 2),
					datagrams: 12000000,
					streams: 120000,
				})),
			},
			clientSummaries: Array.from({ length: 10 }, (_, i) => ({
				clientIndex: i,
				stdout: transcript(8000 + (i % 2), false),
				stderr: "",
				expiredTicks: 0,
				lateSends: 0,
				maxScheduleLagNs: 0,
				maxSubmissionNs: 0,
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
			overloadClientSummaries: [0, 1].map((i) => ({
				clientIndex: 10 + i,
				serverPort: 8000 + i,
				requestedSessions: 32,
				okSessions: 0,
				successRate: 0,
				sessionErrors: 32,
				stdout: transcript(8000 + i, true),
				stderr: refusal.repeat(32),
				exitCode: 1,
				exitSignal: null,
				timedOut: false,
				forceKilled: false,
				stdoutDrainTimedOut: false,
				stderrDrainTimedOut: false,
				datagramsSent: 0,
				datagramErrors: 0,
				streamsOpened: 0,
				loadStreamsOpened: 0,
				streamErrors: 0,
				skippedTicks: 0,
				expiredTicks: 0,
				lateSends: 0,
				maxScheduleLagNs: 0,
				maxSubmissionNs: 0,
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
					ratio: 1.3333,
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
test("a grouped-datagram run cannot enter the calibration series", () => {
	const configured = fixture();
	configured.config.datagramGroup = 12;
	const marked = fixture();
	marked.summary.scenario = "grouped-datagrams";
	expect(matchesProfile(fixture())).toBe(true);
	for (const a of [configured, marked]) {
		expect(matchesProfile(a)).toBe(false);
		expect(workloadFailures(a)).toEqual(["profile"]);
		expect(() => proposal([a, fixture(2), fixture(3)])).toThrow(
			"three independent passing campaigns",
		);
	}
});
test("hard failures cannot be erased by reporting an empty failure list", () => {
	const a = fixture(),
		s = a.summary;
	s.peakRssMb = s.memory.peak.rssMb = 1024.001;
	s.finalGauges.queuedBytesGlobal = 1;
	const client = s.clientSummaries[0];
	if (!client || client.okSessions === null) throw new Error("client fixture");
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

test("scale overload requires complete independent client and server evidence", () => {
	const verify = (change: Record<string, unknown>) => {
		const a = fixture();
		const c = a.summary.overloadClientSummaries[1];
		if (!c) throw Error("missing second overload client");
		Object.assign(c, change);
		return workloadFailures(a);
	};
	expect(verify({})).toEqual([]);
	expect(verify({ exitCode: 101 }), "crash cannot certify shedding").toContain(
		"overload client 11 incomplete",
	);
	expect(verify({ exitCode: 0 })).toContain("overload client 11 incomplete");
	expect(
		verify({ stdout: undefined }),
		"historical overload output incomplete",
	).toContain("overload client 11 missing transcript");
	expect(
		verify({
			stdout: transcript(8001, true).replace(
				"FAIL (errors present or no successful sessions)",
				"PASS",
			),
		}),
	).toContain(
		"overload client 11 transcript: Error: missing or duplicate PASS or expected refusal verdict",
	);
	expect(
		verify({
			stderr:
				refusal.repeat(31) + "load-client: session connect failed: DNS error\n",
		}),
		"refusal reason required",
	).toContain("overload client 11 unexplained refusal");
	expect(verify({ stderr: refusal.repeat(31) })).toContain(
		"overload client 11 refusal count",
	);
	for (const change of [
		{ timedOut: true },
		{ forceKilled: true },
		{ stdoutDrainTimedOut: true },
		{ stderrDrainTimedOut: true },
		{ exitSignal: "SIGTERM" },
		{ clientIndex: 10 },
		{ serverPort: 8000 },
		{ sessionErrors: 31 },
		{ datagramsSent: 1 },
	]) {
		expect(verify(change)).toContain("overload client 11 incomplete");
	}
	const a = fixture();
	a.summary.overloadEvidence.limitExceededDelta = 32;
	a.summary.overloadEvidence.admissionShedCount = 32;
	expect(
		workloadFailures(a),
		"partial shed does not cover whole cohort",
	).toContain("overload refusal accounting mismatch");
	for (const key of [
		"limitExceededDelta",
		"rateLimitedDelta",
		"admissionShedCount",
	] as const) {
		const single = fixture();
		single.summary.overloadEvidence[key]++;
		expect(workloadFailures(single), "independent overload " + key).toContain(
			"overload refusal accounting mismatch",
		);
	}
	const crashed = a.summary.overloadClientSummaries[1];
	if (!crashed) throw Error("missing overload fixture");
	Object.assign(crashed, { exitCode: 101, stdout: "", stderr: "" });
	expect(workloadFailures(a)).toContain("overload client 11 incomplete");
	a.summary.overloadClientSummaries = [];
	expect(workloadFailures(a)).toContain("overload client inventory");
});

test("scale primary completion requires transcript and process agreement", () => {
	const a = fixture();
	const c = a.summary.clientSummaries[0];
	if (!c) throw Error("missing primary client");
	expect(workloadFailures(a)).toEqual([]);
	c.stderrDrainTimedOut = true;
	expect(workloadFailures(a), "zero exit with retained pipe").toContain(
		"primary client 0: Error: primary process incomplete",
	);
	c.stderrDrainTimedOut = false;
	c.stdout = transcript(8000, false).replace("12001000", "12000999");
	expect(workloadFailures(a), "main counts must match transcript").toContain(
		"primary client 0: Error: primary transcript mismatch",
	);
	delete c.stdout;
	expect(workloadFailures(a)).toContain("primary client 0 missing transcript");
});

test("scale accepts the configured primary stream budget only with attributable errors", () => {
	const c = fixture().summary.clientSummaries[0];
	if (!c || c.okSessions === null) throw Error("missing client");
	const shape = {
		url: "https://192.168.1.1:8000",
		sessions: 1000,
		duration: 60,
		dg: 200,
		st: 2,
		maxErr: 0,
		maxStreamErrors: 1,
		skipProbes: false,
	};
	c.stdout = transcript(8000, false)
		.replace("stream=0)", "stream=1)")
		.replace("opened=124000 err=0", "opened=124000 err=1");
	c.streamErrors = 1;
	c.stderr = "load-client: stream workload failed: not connected\n";
	expect(() => checkPrimary(c, shape)).not.toThrow();
	c.stderr = "thread panicked";
	expect(
		() => checkPrimary(c, shape),
		"primary errors need matching diagnostics",
	).toThrow("primary diagnostics mismatch");
	for (const fatal of ["thread panicked", "incomplete tasks"]) {
		c.stderr = "load-client: stream workload failed: " + fatal + "\n";
		expect(() => checkPrimary(c, shape), "embedded fatal " + fatal).toThrow(
			"primary diagnostics mismatch",
		);
	}
	c.stderr = "load-client: stream probe failed: not connected\n";
	expect(() => checkPrimary(c, shape)).toThrow("primary diagnostics mismatch");
	c.stdout = c.stdout.replace('"uni-echo":1000', '"uni-echo":999');
	expect(() => checkPrimary(c, shape)).not.toThrow();
	c.stdout = c.stdout.replace("opened=124000 err=1", "opened=124000 err=2");
	expect(() => checkPrimary(c, shape), "primary error budget enforced").toThrow(
		"client operation errors",
	);
});

test("scale primary failure parser keeps join-diagnostic suffixed incomplete tasks fatal", () => {
	const c = fixture().summary.clientSummaries[0];
	if (!c || c.okSessions === null) throw Error("missing client");
	const shape = {
		url: "https://192.168.1.1:8000",
		sessions: 1000,
		duration: 60,
		dg: 200,
		st: 2,
		maxErr: 0,
		maxStreamErrors: 1,
		skipProbes: false,
	};
	c.stdout = transcript(8000, false)
		.replace("stream=0)", "stream=1)")
		.replace("opened=124000 err=0", "opened=124000 err=1");
	c.streamErrors = 1;
	c.stderr =
		"load-client: incomplete tasks: overdue=1 panicked=0 cancelled=1 pending=0 | joinDiag cutoffNs=12000000000 scanNs=41200 overdue=1 unknown=0 noRecord=0 wait write=1 t0 write waitedNs=250000000 outcome=cancelled\n";
	expect(
		() => checkPrimary(c, shape),
		"join-diag suffix must not mask the incomplete-tasks primary failure",
	).toThrow("primary diagnostics mismatch");
	c.stdout = c.stdout.replace('"uni-echo":1000', '"uni-echo":999');
	c.stderr =
		"load-client: stream probe failed: incomplete tasks after join cutoff\n";
	expect(
		() => checkPrimary(c, shape),
		"incomplete tasks must stay fatal inside an otherwise allowed probe diagnostic",
	).toThrow("primary diagnostics mismatch");
	c.stderr = "load-client: stream probe failed: not connected\n";
	expect(() => checkPrimary(c, shape)).not.toThrow();
});

test("scale refusal class agrees with server cause deltas", () => {
	const a = fixture();
	const client = a.summary.overloadClientSummaries[0];
	if (!client) throw Error("missing overload fixture");
	client.stderr = client.stderr.replace(
		"session connect failed:",
		"session refused after CONNECT accept:",
	);
	expect(workloadFailures(a)).toEqual([]);
	client.stderr = client.stderr.replace(
		refusal,
		"load-client: session connect failed: server rejected WebTransport session request\n",
	);
	expect(workloadFailures(a), "rate cannot be substituted for cap").toContain(
		"overload refusal accounting mismatch",
	);
	a.summary.overloadEvidence.limitExceededDelta = 63;
	a.summary.overloadEvidence.rateLimitedDelta = 1;
	expect(workloadFailures(a)).toEqual([]);
});

test("residency rejects incomplete primary statistics even after failure labels are erased", () => {
	const a = fixture();
	expect(workloadFailures(a)).toEqual([]);
	const client = a.summary.clientSummaries[0];
	if (!client || client.okSessions === null)
		throw Error("missing primary client");
	client.evidenceError = "Error: primary process incomplete";
	expect(
		workloadFailures(a),
		"retained primary error blocks calibration",
	).toContain("primary client 0 incomplete statistics");
	delete client.evidenceError;
	const incomplete = {
		...client,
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
	};
	const failed: Campaign = {
		...a,
		summary: {
			...a.summary,
			totalOkSessions: null,
			globalSuccessRate: null,
			fairnessGap: null,
			clientSummaries: [incomplete, ...a.summary.clientSummaries.slice(1)],
			trafficAttribution: undefined,
		},
	};
	const unknownTotals: Campaign = {
		...failed,
		summary: {
			...failed.summary,
			totalOkSessions: null,
			globalSuccessRate: null,
			fairnessGap: null,
			clientSummaries: a.summary.clientSummaries,
			trafficAttribution: undefined,
		},
	};
	expect(
		workloadFailures(unknownTotals),
		"unknown aggregate is not an offer",
	).toContain("incomplete primary statistics");
	expect(
		workloadFailures(failed),
		"null client cannot certify a transcript",
	).toContain("primary client 0 incomplete statistics");
	expect(() => proposal([failed, fixture(2), fixture(3)])).toThrow(
		"independent passing campaigns",
	);
	expect(
		assess(failed).failures,
		"assessment retains evidence failure",
	).toContain("primary client 0 incomplete statistics");
	expect(assess(failed).eligibleForPromotion).toBe(false);
	for (const key of [
		"totalOkSessions",
		"globalSuccessRate",
		"fairnessGap",
	] as const) {
		const single = fixture();
		single.summary[key] = null;
		expect(workloadFailures(single), "isolated unknown " + key).toContain(
			"incomplete primary statistics",
		);
	}
	for (const key of [
		"sessionErrors",
		"datagramsSent",
		"datagramErrors",
		"streamsOpened",
		"loadStreamsOpened",
		"streamErrors",
		"skippedTicks",
		"expiredTicks",
		"lateSends",
		"maxScheduleLagNs",
		"maxSubmissionNs",
	] as const) {
		const single = fixture();
		const row = single.summary.clientSummaries[0];
		if (!row) throw Error("missing primary");
		Object.assign(row, { [key]: null });
		expect(workloadFailures(single), "isolated missing " + key).toContain(
			"primary client 0: Error: primary transcript mismatch",
		);
	}
	const missingOk = fixture();
	const missingRate = fixture();
	const firstOk = missingOk.summary.clientSummaries[0];
	const firstRate = missingRate.summary.clientSummaries[0];
	if (!firstOk || !firstRate) throw Error("missing primary client");
	Object.assign(firstOk, { okSessions: null });
	Object.assign(firstRate, { successRate: null });
	expect(workloadFailures(missingOk), "isolated missing okSessions").toContain(
		"primary client 0 incomplete statistics",
	);
	expect(
		workloadFailures(missingRate),
		"isolated missing successRate",
	).toContain("offer");
	const attributed = fixture();
	attributed.summary.trafficAttribution = {
		serverLatencyScope: "campaign-including-setup",
		clientWorkload: attributed.summary.clientSummaries.map((c) => ({
			clientIndex: c.clientIndex,
			port: c.serverPort,
			datagrams: 12000000,
			streams: 120000,
		})),
	};
	expect(workloadFailures(attributed)).toEqual([]);
	const first = attributed.summary.trafficAttribution.clientWorkload[0];
	if (!first) throw Error("missing attribution");
	Object.assign(first, { streams: null });
	expect(
		workloadFailures(attributed),
		"unknown workload stream attribution",
	).toContain("incomplete primary statistics");
	Object.assign(first, { streams: 120000, datagrams: null });
	expect(
		workloadFailures(attributed),
		"unknown workload datagram attribution",
	).toContain("incomplete primary statistics");
});

test("residency reconciles source, server slots, client offers and latency", () => {
	const a = fixture(),
		s = a.summary;
	expect(workloadFailures(a)).toEqual([]);
	s.fairnessGap = 0.04;
	expect(workloadFailures(a), "uniform success implies zero gap").toContain(
		"service",
	);
	s.fairnessGap = 0;
	s.peakLiveSessions = 9999.5;
	expect(workloadFailures(a), "live sessions are whole").toContain("service");
	s.peakLiveSessions = 10000;
	s.sourceIdentityProof.prefixes = ["127.0.0.0/24"];
	expect(workloadFailures(a), "observed prefixes must agree").toContain(
		"profile",
	);
	s.sourceIdentityProof.prefixes = ["192.168.2.0/24"];
	expect(workloadFailures(a), "LAN prefix mismatch").toEqual(["profile"]);
	s.sourceIdentityProof.prefixes = ["192.168.1.0/24"];
	s.serverStreamsAcceptedByPort[8000] = 19999;
	expect(workloadFailures(a), "all four probe streams on each slot").toContain(
		"probe ports",
	);
	s.serverStreamsAcceptedByPort[8000] = 20000;
	const first = s.trafficAttribution?.clientWorkload[0];
	if (!first) throw Error("missing attribution");
	first.datagrams = 12001000;
	expect(workloadFailures(a), "attribution excludes setup datagrams").toContain(
		"attribution",
	);
	first.datagrams = 12000000;
	first.streams = 124000;
	expect(workloadFailures(a), "attribution excludes setup streams").toContain(
		"attribution",
	);
	first.streams = 120000;
	const firstPort = s.latencyByPort?.handshake[0];
	if (!firstPort || firstPort.status !== "observed")
		throw Error("missing handshake evidence");
	firstPort.p99Ms = 301;
	firstPort.p999Ms = 301;
	expect(workloadFailures(a), "p99 agrees with worst port").toContain(
		"latency ports",
	);
	firstPort.p99Ms = 300;
	firstPort.p999Ms = 300;
	s.p99HandshakeMs = 250;
	expect(workloadFailures(a), "in-budget worst port mismatch").toEqual([
		"latency ports",
	]);
	s.p99HandshakeMs = 300;
	expect(workloadFailures(a)).toEqual([]);
	// A single port metadata change must fail independently of the raw URL.
	const second = s.overloadClientSummaries[1];
	if (!second?.stdout) throw Error("missing second overload client");
	second.serverPort = 8000;
	expect(workloadFailures(a), "overload port metadata only").toContain(
		"overload client 11 incomplete",
	);
	second.serverPort = 8001;
	second.stdout = transcript(8000, true);
	expect(
		workloadFailures(a).some((reason) =>
			reason.startsWith("overload client 11 transcript:"),
		),
		"overload URL only",
	).toBe(true);
	second.serverPort = 8000;
	expect(workloadFailures(a), "overload rerouted to first port").toContain(
		"overload client 11 incomplete",
	);

	// Force equality while preserving the alternation predicate.
	const collapsed = fixture();
	for (const client of collapsed.summary.clientSummaries) {
		client.serverPort = 8000;
		client.stdout = transcript(8000, false);
	}
	const collapsedOverload = collapsed.summary.overloadClientSummaries[1];
	if (!collapsedOverload) throw Error("missing second overload slot");
	collapsedOverload.serverPort = 8000;
	collapsedOverload.stdout = transcript(8000, true);
	expect(
		workloadFailures(collapsed),
		"two distinct overload targets required",
	).toContain("assignment");
	// Keep distinct targets and balanced counts. Only the later alternation is wrong.
	const swapped = fixture();
	for (const index of [2, 3]) {
		const client = swapped.summary.clientSummaries[index];
		const traffic = swapped.summary.trafficAttribution?.clientWorkload[index];
		if (!client || !traffic) throw Error("missing primary assignment");
		const port = index === 2 ? 8001 : 8000;
		client.serverPort = port;
		client.stdout = transcript(port, false);
		traffic.port = port;
	}
	expect(
		workloadFailures(swapped),
		"primary clients alternate by index",
	).toEqual(["assignment"]);
});

test("residency rejects inconsistent charged-memory evidence", () => {
	const a = fixture(),
		s = a.summary;
	expect(workloadFailures(a)).toEqual([]);
	s.memory.postClose.heapUsedMb = -1;
	expect(
		workloadFailures(a),
		"negative heap cannot certify recovery",
	).toContain("heap");
	s.memory.postClose.heapUsedMb = 2;
	s.reviewRequired[0] =
		"cold-start residency delta requires review: delta=1.00MB cap=13.1MB (informational ratio=1.333)";
	expect(workloadFailures(a), "cold diagnostic text must agree").toContain(
		"legacy",
	);
});

test("residency reconciles all observed latency counts with accepted probe sessions", () => {
	const a = fixture();
	expect(workloadFailures(a)).toEqual([]);
	const hist = a.summary.latencyByPort;
	if (!hist) throw Error("missing latency rows");
	const handshake = hist.handshake[0],
		enqueue = hist.datagramEnqueue[1],
		opening = hist.streamOpen[0];
	if (
		!handshake ||
		handshake.status !== "observed" ||
		!enqueue ||
		enqueue.status !== "observed" ||
		!opening ||
		opening.status !== "observed"
	)
		throw Error("missing observation");
	handshake.count = 4999;
	expect(
		workloadFailures(a),
		"every admitted handshake must be timed",
	).toContain("latency ports");
	handshake.count = 5000;
	enqueue.count = 5001;
	expect(
		workloadFailures(a),
		"extra enqueue samples cannot replace probe evidence",
	).toContain("latency ports");
	enqueue.count = 5000;
	opening.count = 1;
	expect(
		workloadFailures(a),
		"a single uni latency cannot stand for the full port",
	).toContain("latency ports");
	opening.count = 5000;
	expect(workloadFailures(a)).toEqual([]);
});

test("rejects stale or conflicting toolchain scale evidence", () => {
	// Residency evidence recorded on the superseded 1.95.0 pin, on a
	// floating or suffix-less toolchain label, or on a different patch is
	// not 1.100.1 profile evidence. The fixture itself must still pass.
	expect(matchesProfile(fixture())).toBe(true);
	for (const rustcVersion of [
		"rustc 1.95.0 (test)",
		"rustc 1.100.1",
		"rustc stable (test)",
		"rustc 1.100.0 (test)",
	]) {
		const a = fixture();
		a.rustcVersion = rustcVersion;
		expect(matchesProfile(a), rustcVersion).toBe(false);
	}
});
