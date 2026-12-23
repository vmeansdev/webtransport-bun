import { isIPv4 } from "node:net";
import { isDeepStrictEqual } from "node:util";
import { checkPrimary, overloadClientFailures } from "./client-transcript.ts";
import {
	type buildArtifactDocument,
	evaluateOverloadEvidence,
	evaluateSourceIdentityProof,
	evaluateWorkloadEvidence,
	isPromotable,
	recoveredToSteadyBaseline,
	type ScaleCampaignConfig,
} from "./distributed-scale.ts";
import {
	type LinuxRollup,
	partition,
	residencyGrowth,
} from "./linux-residency.ts";

export type Campaign = ReturnType<typeof buildArtifactDocument>;
export const profile = "linux-x64-bun145-glibc244-mixed-10k-v1";
export const fingerprint = {
	label: "distributed-scale",
	sessions: 10000,
	durationSec: 60,
	serverCount: 2,
	clientCount: 10,
	basePort: 0,
	datagramsPerSec: 200,
	streamsPerSec: 2,
	workloadMode: "probe",
	minDeliveryRatio: 0.95,
	minSuccessRate: 1,
	maxRssMb: 1024,
	maxRecoveryRssRatio: 1.25,
	maxFairnessGap: 0.05,
	maxStreamErrorRate: 0,
	p99HandshakeMs: 300,
	p99DatagramEnqueueMs: 10,
	p99StreamOpenMs: 20,
	minLiveSessions: 9000,
	minLiveSetHoldMs: 1000,
	minSourceIdentityCount: 2,
	overloadSessionsPerServer: 32,
	overloadRecoveryTimeoutMs: 15000,
	clientTargetHost: "127.0.0.1",
} as const satisfies Omit<
	ScaleCampaignConfig,
	"artifactPath" | "clientLaunches"
>;

// This selects a calibration series, never a release waiver. Require the actual
// server-observed peers in addition to the requested launch topology.
export function matchesProfile(a: Campaign): boolean {
	const { artifactPath, clientLaunches, ...config } = a.config;
	const h = a.residencyHost;
	const s = a.summary;
	const proof = s.sourceIdentityProof;
	return (
		!!artifactPath &&
		config.datagramGroup === undefined &&
		s.scenario === undefined &&
		isDeepStrictEqual(config, fingerprint) &&
		clientLaunches?.length === 10 &&
		clientLaunches.every(
			(l, i) =>
				l.label === (i === 2 ? "mac" : "linux") &&
				l.urlHost === clientLaunches[0]?.urlHost,
		) &&
		!!h &&
		Number.isSafeInteger(h.pid) &&
		h.pid > 0 &&
		h.platform === "linux" &&
		h.arch === "x64" &&
		h.glibc === "glibc 2.44" &&
		h.isolatedTcache === true &&
		h.addonOverride === false &&
		h.serverWorkers === "6" &&
		h.tokioWorkers === "2" &&
		h.batch === "64" &&
		a.bunVersion === "1.5.0" &&
		a.rustcVersion?.startsWith("rustc 1.100.1 ") === true &&
		a.serverReceiveRuntimeRequested === "dedicated" &&
		a.loadClientEnv.clientBinOverridden === false &&
		a.loadClientEnv.probeTimeoutMs === null &&
		a.source.dirty === false &&
		/^[a-f0-9]{40}$/.test(a.source.sha ?? "") &&
		a.transportPolicy.revision ===
			"native-h1a-flow-control-h1b-datagram-rx256k-tx64k" &&
		s.rampMs === 16000 &&
		s.sessions === 10000 &&
		s.durationSec === 60 &&
		s.clientCount === 10 &&
		s.serverCount === 2 &&
		s.sourceIdentityCount === 2 &&
		evaluateSourceIdentityProof(proof, 2).length === 0 &&
		s.sourcePrefixCount === proof.sourcePrefixCount &&
		proof.kind === "server-observed-peer-ip" &&
		proof.environment === "external-observed" &&
		proof.sourceIdentityCount === 2 &&
		proof.identities.length === 2 &&
		new Set(proof.identities).size === 2 &&
		proof.identities.includes(clientLaunches[0]?.urlHost ?? "") &&
		proof.identities.every(
			(ip) => isIPv4(ip) && ip.startsWith("192.168.") && !/\.(0|255)$/.test(ip),
		) &&
		new Set(proof.identities.map((ip) => ip.slice(0, ip.lastIndexOf("."))))
			.size === 1
	);
}

export type Limits = { clean: number; residual: number };
export function freezeLimits(samples: Limits[]) {
	if (samples.length !== 3)
		throw new Error("three predeclared measurements required");
	const limits = { clean: 0, residual: 0 };
	for (const k of ["clean", "residual"] as const) {
		const xs = samples.map((v) => v[k]);
		if (!xs.every((v) => Number.isSafeInteger(v) && v >= 0))
			throw new Error("invalid growth");
		const maximum = Math.max(...xs);
		if (maximum - Math.min(...xs) > 2048)
			throw new Error("component spread exceeds 2 MiB");
		limits[k] = Math.ceil(maximum / 1024) * 1024;
	}
	return limits;
}

export function withinLimits(
	cold: LinuxRollup | undefined,
	post: LinuxRollup | undefined,
	limits: Limits,
) {
	const g = residencyGrowth(cold, post);
	return (
		!!g &&
		[limits.clean, limits.residual].every(
			(n) => Number.isSafeInteger(n) && n >= 0,
		) &&
		g.clean <= limits.clean &&
		g.residual <= limits.residual &&
		g.total <= limits.clean + limits.residual
	);
}

export function recoveryWithinBudget(ready?: LinuxRollup, post?: LinuxRollup) {
	const r = partition(ready),
		p = partition(post);
	return (
		!!ready &&
		!!post &&
		post.atMs > ready.atMs &&
		!!r &&
		!!p &&
		r.charged > 0 &&
		p.charged > 0 &&
		p.charged * 4 <= r.charged * 5
	);
}

// Revalidate the client records independently of the campaign verdict.
// Historical documents missing raw transcripts cannot qualify a new run.
export function campaignClientFailures(a: Campaign) {
	const { clientSummaries, overloadClientSummaries, overloadEvidence } =
		a.summary;
	const failures: string[] = [];
	const url = (index: number, port: number) =>
		`https://${a.config.clientLaunches?.[index]?.urlHost?.trim()}:${port}`;
	for (const [i, c] of clientSummaries.entries()) {
		if (c.okSessions === null || c.evidenceError !== undefined)
			failures.push(`primary client ${i} incomplete statistics`);
		else if (typeof c.stdout !== "string")
			failures.push(`primary client ${i} missing transcript`);
		else
			try {
				checkPrimary(c, {
					url: url(i, c.serverPort),
					sessions: 1000,
					duration: 60,
					dg: 200,
					st: 2,
					maxErr: 0,
					skipProbes: false,
				});
			} catch (error) {
				failures.push(`primary client ${i}: ${String(error)}`);
			}
	}
	const plans = [0, 1].map((i) => {
		const serverPort = clientSummaries[i]?.serverPort ?? 0;
		return {
			clientIndex: 10 + i,
			serverPort,
			requestedSessions: 32,
			duration: 5,
			url: url(i, serverPort),
		};
	});
	failures.push(
		...overloadClientFailures(overloadClientSummaries, plans, overloadEvidence),
	);
	return failures;
}

// A calibration report is intentionally distinct from the artifact's release
// decision. In particular it cannot clear a review or authorize publication.
export function workloadFailures(a: Campaign): string[] {
	const s = a.summary,
		m = s.memory,
		failures: string[] = [];
	if (!matchesProfile(a)) failures.push("profile");
	failures.push(...campaignClientFailures(a));
	const d = m.coldStartDiagnostic;
	const delta = Number(
		(
			Number(m.postClose.physFootprintMb) - Number(m.coldStart.physFootprintMb)
		).toFixed(3),
	);
	if (
		d.capMb !== 13.1 ||
		d.ratio !==
			Number(
				(
					Number(m.postClose.physFootprintMb) /
					Number(m.coldStart.physFootprintMb)
				).toFixed(4),
			) ||
		(delta > 13.1 &&
			s.reviewRequired?.[0] !==
				`cold-start residency delta requires review: delta=${delta.toFixed(2)}MB cap=13.1MB (informational ratio=${d.ratio?.toFixed(3)})`) ||
		d.threshold !== 1.25 ||
		d.deltaMb !== delta ||
		d.status !== (delta > 13.1 ? "review-required" : "pass") ||
		s.reviewRequired?.length !== (delta > 13.1 ? 1 : 0) ||
		a.promotable !== isPromotable(s)
	)
		failures.push("legacy");
	if (
		a.acknowledgedReviewRequired !== false ||
		!Array.isArray(s.failures) ||
		s.failures.length ||
		!Array.isArray(s.reviewRequired) ||
		s.reviewRequired.some(
			(v) => !v.startsWith("cold-start residency delta requires review:"),
		)
	)
		failures.push("gate");
	if (
		s.totalRequestedSessions !== 10000 ||
		s.totalOkSessions !== 10000 ||
		s.globalSuccessRate !== 1 ||
		!Number.isSafeInteger(s.peakLiveSessions) ||
		!between(s.peakLiveSessions, 9000, 10000) ||
		!between(s.liveSetHeldMs, 1000, Infinity) ||
		s.fairnessGap !== 0 || // All ten successful generators must report 100%.
		!between(s.p99HandshakeMs, 0, 300) ||
		!between(s.p99DatagramEnqueueMs, 0, 10) ||
		!between(s.p99StreamOpenMs, 0, 20) ||
		s.serverDatagramErrors !== 0 ||
		s.serverStreamErrors !== 0
	)
		failures.push("service");
	checkClientTraffic(s, failures);
	const o = s.overloadEvidence;
	if (
		o.steadyStateBeforeOverload.sessionsActive !== 10000 ||
		o.attemptedSessions !== 64 ||
		o.acceptedSessions !== 0 ||
		o.rejectedSessions !== 64 ||
		!o.recoveredGauges ||
		evaluateOverloadEvidence(o).length ||
		!recoveredToSteadyBaseline(
			o.steadyStateBeforeOverload,
			o.recoveredGauges,
		) ||
		!between(o.recoveryDurationMs, 0, 15000) ||
		!(o.limitExceededDelta + o.rateLimitedDelta > 0) ||
		!(o.admissionShedCount > 0)
	)
		failures.push("overload");
	const g = s.finalGauges,
		n = s.nativeOwnerTelemetry.postClose;
	if (
		n.available !== true ||
		[
			g.sessionsActive,
			g.sessionTasksActive,
			g.streamTasksActive,
			g.streamsActive,
			g.handshakesInFlight,
			g.queuedBytesGlobal,
			n.sessionRegistryEntries,
			n.trackedTasks,
			n.rateLimitEntries,
			n.bidiHandlesLive,
			n.uniSendHandlesLive,
			n.uniRecvHandlesLive,
		].some((x) => x !== 0)
	)
		failures.push("owners");
	// Cold and ready initialize the sampled peak. The pre-close and
	// post-close comparators are taken after periodic sampling stops.
	if (
		!between(s.peakRssMb, 1, 1024) ||
		s.peakRssMb !== m.peak.rssMb ||
		!between(m.coldStart.rssMb, Number.MIN_VALUE, s.peakRssMb) ||
		!between(m.serviceReady.rssMb, Number.MIN_VALUE, s.peakRssMb)
	)
		failures.push("peak");
	const w = m.warmup;
	if (
		w.kind !== "same-process-native-server-create-close" ||
		w.streamStackWarmed !== true ||
		w.datagramStackWarmed !== true ||
		w.datagramWarmupDatagramsReceived !== 2 ||
		w.streamWarmupStreamsOpened !== 2 ||
		w.serverWarmupCycles !== 1 ||
		w.serversWarmed !== 2 ||
		w.streamWarmupSessions !== 2 ||
		w.datagramWarmupSessions !== 2 ||
		w.processRestarted !== false ||
		w.sameProcess !== true ||
		w.nativeClientPrewarmed !== false ||
		!isDeepStrictEqual(m.serviceReady, m.recoveryBaseline) ||
		a.authoritativeRssBaseline !== "service-ready" ||
		!recoveryWithinBudget(m.serviceReady.linuxRollup, m.postClose.linuxRollup)
	)
		failures.push("recovery");
	let last = 0;
	for (const sample of [m.coldStart, m.serviceReady, m.preClose, m.postClose]) {
		const r = sample.linuxRollup,
			p = partition(r);
		if (
			!r ||
			!p ||
			r.atMs <= last ||
			sample.physFootprintMb !== Number((p.charged / 1024).toFixed(3))
		)
			failures.push("rollup");
		last = r?.atMs ?? 0;
	}
	if (
		m.chargedMetric !== "smaps-lazyfree" ||
		!between(m.coldStart.heapUsedMb, 0, Infinity) ||
		!between(m.postClose.heapUsedMb, 0, Infinity) ||
		!between(m.postClose.heapUsedMb - m.coldStart.heapUsedMb, -Infinity, 1)
	)
		failures.push("heap");
	return failures;
}

// Reject absent primary measurements before summing per-port traffic.
// A null submission count is unknown, never a zero or an inferred offer.
function checkClientTraffic(s: Campaign["summary"], failures: string[]) {
	if (
		s.totalOkSessions === null ||
		s.globalSuccessRate === null ||
		s.fairnessGap === null ||
		s.trafficAttribution?.clientWorkload.some(
			(row) => row.datagrams === null || row.streams === null,
		) ||
		s.clientSummaries.some(
			(c) =>
				c.okSessions === null ||
				c.datagramsSent === null ||
				c.evidenceError !== undefined,
		)
	) {
		failures.push("incomplete primary statistics");
		return;
	}
	if (
		evaluateWorkloadEvidence({
			...s,
			datagramsPerSec: 200,
			streamsPerSec: 2,
			workloadMode: "probe",
			minDeliveryRatio: 0.95,
		}).length
	)
		failures.push("traffic");
	const clients = s.clientSummaries;
	const ports = new Set(clients.map((c) => c.serverPort));
	const targets = [clients[0]?.serverPort, clients[1]?.serverPort];
	if (
		targets[0] === targets[1] ||
		clients.some((c, i) => c.serverPort !== targets[i % 2])
	)
		failures.push("assignment");
	if (
		!isDeepStrictEqual(
			s.serverStreamsAcceptedByPort,
			Object.fromEntries([...ports].map((port) => [port, 20000])),
		)
	)
		failures.push("probe ports");
	if (
		!isDeepStrictEqual(s.trafficAttribution, {
			serverLatencyScope: "campaign-including-setup",
			clientWorkload: clients.map((c) => ({
				clientIndex: c.clientIndex,
				port: c.serverPort,
				datagrams: c.datagramsSent - 1000,
				streams: c.loadStreamsOpened,
			})),
		})
	)
		failures.push("attribution");
	for (const [entries, maximum] of [
		[s.latencyByPort?.handshake, s.p99HandshakeMs],
		[s.latencyByPort?.datagramEnqueue, s.p99DatagramEnqueueMs],
		[s.latencyByPort?.streamOpen, s.p99StreamOpenMs],
	] as const) {
		let worst = 0;
		const unseen = new Set(ports);
		if (
			!Array.isArray(entries) ||
			entries.length !== 2 ||
			entries.some((row) => {
				if (
					!row ||
					!unseen.delete(row.port) ||
					row.status !== "observed" ||
					// Five generators x 1000 successful sessions on this port.
					// Each contributes a handshake, a datagram echo and a
					// server-created uni reply. Refusals add none.
					row.count !== 5000 ||
					!Number.isSafeInteger(row.overflow) ||
					row.overflow < 0 ||
					row.overflow > Math.floor(row.count / 100) ||
					!between(row.p50Ms, 0, Infinity) ||
					!between(row.p95Ms, row.p50Ms, Infinity) ||
					!between(row.p99Ms, row.p95Ms, Infinity) ||
					(row.overflow > Math.floor(row.count / 1000)
						? row.p999Ms !== null
						: !between(row.p999Ms, row.p99Ms, Infinity))
				)
					return true;
				worst = Math.max(worst, row.p99Ms);
				return false;
			}) ||
			unseen.size ||
			worst !== maximum
		)
			failures.push("latency ports");
	}
	if (
		clients.length !== 10 ||
		ports.size !== 2 ||
		s.serverDatagramSends !== 10000 ||
		s.serverBidiStreamsOpened !== 20000 ||
		s.serverUniStreamsOpened !== 10000 ||
		s.serverStreamsAccepted !== 40000 ||
		clients.some(
			(c, i) =>
				c.clientIndex !== i ||
				c.requestedSessions !== 1000 ||
				c.okSessions !== 1000 ||
				c.successRate !== 1 ||
				c.streamsOpened !== Number(c.loadStreamsOpened) + 4000 ||
				c.sessionErrors !== 0 ||
				c.streamErrors !== 0 ||
				c.datagramErrors !== 0 ||
				c.exitCode !== 0 ||
				c.exitSignal !== null ||
				[
					c.timedOut,
					c.forceKilled,
					c.stdoutDrainTimedOut,
					c.stderrDrainTimedOut,
				].some((x) => x !== false) ||
				!Number.isSafeInteger(c.skippedTicks) ||
				!Number.isSafeInteger(c.datagramsSent) ||
				c.datagramsSent - 1000 + (c.skippedTicks ?? NaN) !== 12000000 ||
				!between(c.datagramsSent - 1000, 11400000, 12000000) ||
				!Number.isSafeInteger(c.loadStreamsOpened) ||
				!between(c.loadStreamsOpened, 114000, 120000),
		)
	)
		failures.push("offer");
	let total = 0;
	for (const port of ports) {
		const group = clients.filter((c) => c.serverPort === port);
		const submitted = group.reduce((n, c) => n + c.datagramsSent - 1000, 0);
		const received = s.serverDatagramsReceivedByPort[port] ?? NaN;
		if (
			!Number.isInteger(port) ||
			!between(port, 1, 65535) ||
			group.length !== 5 ||
			!Number.isSafeInteger(received) ||
			!between(received - 5000, submitted * 0.95, submitted)
		)
			failures.push("delivery");
		total += received;
	}
	if (
		total !== s.serverDatagramsReceived ||
		Object.keys(s.serverDatagramsReceivedByPort).length !== 2
	)
		failures.push("port counts");
}
function between(n: unknown, min: number, max: number): n is number {
	return typeof n === "number" && Number.isFinite(n) && n >= min && n <= max;
}
