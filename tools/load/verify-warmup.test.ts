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
			clientTargetHost: "127.0.0.1",
			clientLaunches: [
				{ label: "local", commandPrefix: [] as string[], urlHost: "127.0.0.1" },
			],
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
			serverEndpoints: [{ host: "0.0.0.0", port: 40000 }],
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
					serverPort: 40000,
					stdout:
						[
							"load-client: arrival=uniform tick_hz=64 latency_stamp=false",
							`load-client: mode=load url=https://127.0.0.1:40000 sessions=${sessions} duration=10s datagrams/s=100 streams/s=1 payload_bytes=0 hold_ms=1000 skip_probes=true budgets(session=0, datagram=0, stream=0)`,
							"load-client: summary " +
								JSON.stringify({
									mode: "load",
									requiredOperationClasses: [
										"datagram-echo",
										"uni-echo",
										"bidi-echo",
										"stream-reset",
										"stop-sending",
									],
									observedOperationCounts: {
										"datagram-echo": 0,
										"uni-echo": 0,
										"bidi-echo": 0,
										"stream-reset": 0,
										"stop-sending": 0,
									},
									observedReconnects: 0,
									datagramsReceived: 0,
									datagramBytesSent: 0,
									datagramBytesReceived: 0,
								}),
							`load-client: sessions ok=${sessions} err=0`,
							"load-client: skipped ticks=0",
							"load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0",
							`load-client: datagrams sent=${sessions * 1000} err=0`,
							"load-client: datagrams received=0 bytes tx=0 rx=0",
							`load-client: streams opened=${sessions * 10} err=0`,
							`load-client: load streams opened=${sessions * 10}`,
							"load-client: PASS",
						].join("\n") + "\n",
					stderr: "",
					skippedTicks: 0,
					expiredTicks: 0,
					lateSends: 0,
					maxScheduleLagNs: 0,
					maxSubmissionNs: 0,
					loadStreamsOpened: sessions * 10,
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
				for (const child of a.summary.clientSummaries) {
					const extra = child.requestedSessions * a.config.durationSec;
					const previous = child.datagramsSent;
					child.datagramsSent += extra;
					child.stdout = child.stdout
						.replace("datagrams/s=100", "datagrams/s=101")
						.replace(`datagrams sent=${previous}`, `datagrams sent=${child.datagramsSent}`);
				}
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

test("warmup validates scheduled traffic and independent endpoint identities", () => {
	const tiny = campaign(4, 1, 0);
	const large = campaign(200, 2, 0);
	large.config.clientTargetHost = "target.example";
	large.config.clientLaunches = [
		{ label: "remote", commandPrefix: [], urlHost: "target.example" },
	];
	tiny.config.clientTargetHost = "target.example";
	tiny.config.clientLaunches = [
		{ label: "remote", commandPrefix: [], urlHost: "target.example" },
	];
	for (const a of [tiny, large]) {
		const c = a.summary.clientSummaries[0]!;
		c.stdout = c.stdout.replace("127.0.0.1", "target.example");
	}
	expect(() => verifyWarmup([tiny, large])).not.toThrow();
	const wrongTarget = structuredClone(large);
	wrongTarget.summary.clientSummaries[0]!.stdout =
		wrongTarget.summary.clientSummaries[0]!.stdout.replace(
			"target.example",
			"wrong.example",
		);
	expect(() => verifyWarmup([tiny, wrongTarget])).toThrow("wrong client shape");
	const wrongPort = structuredClone(large);
	const child = wrongPort.summary.clientSummaries[0]!;
	child.serverPort = 40001;
	child.stdout = child.stdout.replace(":40000", ":40001");
	expect(() => verifyWarmup([tiny, wrongPort])).toThrow("endpoint mismatch");
	const under = structuredClone(large);
	const u = under.summary.clientSummaries[0]!;
	u.datagramsSent = 189999;
	u.stdout = u.stdout.replace(/datagrams sent=\d+/, "datagrams sent=189999");
	expect(() => verifyWarmup([tiny, under])).toThrow("insufficient scheduled");
	u.datagramsSent++;
	u.stdout = u.stdout.replace("datagrams sent=189999", "datagrams sent=190000");
	expect(() => verifyWarmup([tiny, under])).not.toThrow();
});

test("warmup requires endpoint metadata", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	Reflect.deleteProperty(b.summary, "serverEndpoints");
	expect(() => verifyWarmup([a, b])).toThrow("invalid server endpoints");
});
test("warmup requires valid bound ports", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	b.summary.serverEndpoints[0]!.port = 0;
	expect(() => verifyWarmup([a, b])).toThrow("invalid server endpoints");
	b.summary.serverEndpoints[0]!.port = 65536;
	expect(() => verifyWarmup([a, b])).toThrow("invalid server endpoints");
});
test("warmup rejects pressure mode", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	a.config.workloadMode = "unread-pressure";
	b.config.workloadMode = "unread-pressure";
	expect(() => verifyWarmup([a, b])).toThrow("unsupported warmup workload");
});
test("warmup requires load stream count", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	Reflect.deleteProperty(b.summary.clientSummaries[0]!, "loadStreamsOpened");
	expect(() => verifyWarmup([a, b])).toThrow();
});
test("warmup requires delivery ratio floor", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	a.config.minDeliveryRatio = 0.949;
	b.config.minDeliveryRatio = 0.949;
	expect(() => verifyWarmup([a, b])).toThrow("unsupported warmup workload");
	a.config.minDeliveryRatio = 0.95;
	b.config.minDeliveryRatio = 1.01;
	expect(() => verifyWarmup([a, b])).toThrow(
		"invalid comparison configuration",
	);
});
test("warmup rejects incomplete reader evidence", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	for (const x of [a, b]) {
		x.config.workloadMode = "single-reader";
		x.summary.clientSummaries[0]!.stdout = x.summary.clientSummaries[0]!.stdout;
	}
	expect(() => verifyWarmup([a, b])).toThrow(
		"invalid reader workload evidence",
	);
});

test("warmup excludes probe setup from scheduled traffic", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	for (const x of [a, b]) {
		x.config.workloadMode = "probe";
		const c = x.summary.clientSummaries[0]!,
			n = x.config.sessions;
		c.datagramsSent += n;
		c.streamsOpened += 4 * n;
		const lines = c.stdout.split("\n");
		lines[1] = lines[1]!.replace("skip_probes=true", "skip_probes=false");
		const summary = JSON.parse(lines[2]!.slice("load-client: summary ".length));
		for (const key of Object.keys(summary.observedOperationCounts))
			summary.observedOperationCounts[key] = n;
		summary.datagramsReceived = n;
		lines[2] = "load-client: summary " + JSON.stringify(summary);
		lines[6] = `load-client: datagrams sent=${c.datagramsSent} err=0`;
		lines[7] = `load-client: datagrams received=${n} bytes tx=0 rx=0`;
		lines[8] = `load-client: streams opened=${c.streamsOpened} err=0`;
		c.stdout = lines.join("\n");
	}
	expect(() => verifyWarmup([a, b])).not.toThrow();
	const c = b.summary.clientSummaries[0]!;
	c.datagramsSent = 190199;
	c.stdout = c.stdout.replace("datagrams sent=200200", "datagrams sent=190199");
	expect(() => verifyWarmup([a, b])).toThrow("insufficient scheduled");
});

test("warmup rejects coherent swapped server assignments", () => {
	function two(n: number, pid: number) {
		const a = campaign(n, pid, 0);
		a.config.serverCount = 2;
		a.config.clientCount = 2;
		a.summary.serverCount = 2;
		a.summary.clientCount = 2;
		a.summary.serverEndpoints = [
			{ host: "0.0.0.0", port: 40000 },
			{ host: "0.0.0.0", port: 40001 },
		];
		a.summary.memory.warmup.serversWarmed = 2;
		a.summary.memory.warmup.streamWarmupSessions = 2;
		a.summary.memory.warmup.streamWarmupStreamsOpened = 2;
		a.summary.memory.warmup.datagramWarmupSessions = 2;
		a.summary.memory.warmup.datagramWarmupDatagramsReceived = 2;
		const template = a.summary.clientSummaries[0]!;
		a.summary.clientSummaries = [0, 1].map((i) => {
			const c = structuredClone(template),
				half = n / 2,
				port = 40000 + i;
			c.clientIndex = i;
			c.serverPort = port;
			c.requestedSessions = half;
			c.okSessions = half;
			c.datagramsSent = half * 1000;
			c.streamsOpened = half * 10;
			c.loadStreamsOpened = half * 10;
			c.stdout = c.stdout
				.replace(":40000", `:${port}`)
				.replaceAll(`=${n} duration`, `=${half} duration`)
				.replace(`sessions ok=${n}`, `sessions ok=${half}`)
				.replace(`sent=${n * 1000}`, `sent=${half * 1000}`)
				.replaceAll(`opened=${n * 10}`, `opened=${half * 10}`);
			return c;
		});
		return a;
	}
	const a = two(4, 1),
		b = two(200, 2);
	expect(() => verifyWarmup([a, b])).not.toThrow();
	for (const c of b.summary.clientSummaries) {
		c.serverPort = c.serverPort === 40000 ? 40001 : 40000;
	}
	expect(() => verifyWarmup([a, b])).toThrow("client endpoint mismatch");
	for (const c of b.summary.clientSummaries) {
		const original = c.serverPort === 40000 ? 40001 : 40000;
		c.stdout = c.stdout.replace(`:${original}`, `:${c.serverPort}`);
	}
	expect(() => verifyWarmup([a, b])).toThrow("client endpoint mismatch");
});

test("warmup validates coherent stream boundary", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0),
		c = b.summary.clientSummaries[0]!;
	c.streamsOpened = 1900;
	c.loadStreamsOpened = 1900;
	c.stdout = c.stdout.replaceAll("opened=2000", "opened=1900");
	expect(() => verifyWarmup([a, b])).not.toThrow();
	c.streamsOpened--;
	c.loadStreamsOpened--;
	c.stdout = c.stdout.replaceAll("opened=1900", "opened=1899");
	expect(() => verifyWarmup([a, b])).toThrow("insufficient scheduled workload");
});

test("warmup rejects unsafe scheduled volume", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	for (const x of [a, b]) {
		x.config.durationSec = Number.MAX_SAFE_INTEGER;
		x.summary.durationSec = Number.MAX_SAFE_INTEGER;
		const c = x.summary.clientSummaries[0]!;
		c.stdout = c.stdout.replace(
			"duration=10s",
			`duration=${Number.MAX_SAFE_INTEGER}s`,
		);
	}
	expect(() => verifyWarmup([a, b])).toThrow("insufficient scheduled workload");
});

test("warmup validates matched reader evidence", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	for (const x of [a, b]) {
		x.config.workloadMode = "single-reader";
		const c = x.summary.clientSummaries[0]!,
			total = c.datagramsSent;
		const line = "reader-final token:0:0 1000";
		Object.assign(c, { readerFinal: [line] });
		const lines = c.stdout.split("\n");
		lines.splice(2, 0, line);
		c.stdout = lines.join("\n");
		Object.assign(x.summary, {
			readerCounts: {
				"40000": {
					expected: 1000,
					delivered: 1000,
					discarded: total - 1000,
					id: "token:0:0",
					max: 999,
				},
			},
			serverDatagramSends: 1,
			serverDatagramsReceived: total,
			serverDatagramsReceivedByPort: { "40000": total },
			serverBidiStreamsOpened: 1,
			serverUniStreamsOpened: 1,
			serverStreamsAccepted: c.loadStreamsOpened,
			serverStreamsAcceptedByPort: { "40000": c.loadStreamsOpened },
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: 1,
		});
	}
	expect(() => verifyWarmup([a, b])).not.toThrow();
	Object.assign(b.summary, { readerCounts: {} });
	expect(() => verifyWarmup([a, b])).toThrow(
		"invalid reader workload evidence",
	);
});

test("warmup rounds fractional scheduled threshold upward", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	for (const x of [a, b]) x.config.minDeliveryRatio = 0.950001;
	const c = b.summary.clientSummaries[0]!;
	c.datagramsSent = 190001;
	c.stdout = c.stdout.replace("datagrams sent=200000", "datagrams sent=190001");
	expect(() => verifyWarmup([a, b])).not.toThrow();
	c.datagramsSent--;
	c.stdout = c.stdout.replace("datagrams sent=190001", "datagrams sent=190000");
	expect(() => verifyWarmup([a, b])).toThrow("insufficient scheduled workload");
});

test("warmup requires bound endpoint host", () => {
	const a = campaign(4, 1, 0),
		b = campaign(200, 2, 0);
	b.summary.serverEndpoints[0]!.host = "";
	expect(() => verifyWarmup([a, b])).toThrow("invalid server endpoints");
});
