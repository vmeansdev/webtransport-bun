import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { EventEmitter } from "node:events";
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
	__TESTING__,
	connect,
	createServer,
	type ServerSession,
} from "../../packages/webtransport/src/index.ts";
import { generateLocalhostCert } from "../../packages/webtransport/test/helpers/certs.ts";
import { nextWithTimeout } from "../../packages/webtransport/test/helpers/harness.ts";
import {
	assertWarmupNotLoaded,
	awaitCaptureWithinTimeout,
	awaitTerminatedChild,
	awaitWithTimeout,
	buildArtifactDocument,
	buildMainClientPlans,
	buildMemoryTelemetry,
	buildNativeOwnerTelemetry,
	buildSourceIdentityProof,
	bulkDiscardCount,
	captureReadable,
	closeCampaignServer,
	coldResidencyDeltaCapMb,
	coldStartDiagnosticThreshold,
	configFromEnv,
	diffWorkloadEvidence,
	drainSessionStreamsBeforeDeadline,
	echoProbeAndDrain,
	evaluateOverloadEvidence,
	evaluateSourceIdentityProof,
	evaluateWorkloadEvidence,
	exerciseServerStreamProbe,
	type FinalGauges,
	h7Failures,
	isPromotable,
	lateWorkloadAssessment,
	nativeTransportPolicySnapshot,
	parseLoadClientOutput,
	plannedWarmupSessions,
	ReaderSequence,
	type RunSummary,
	rampWorkloadFailures,
	recoveredToSteadyBaseline,
	reportedSummary,
	runCommandWithBoundedOutput,
	runProbeStreamHandlers,
	runScaleCampaign,
	type ScaleCampaignConfig,
	type WorkloadEvidenceSnapshot,
	scaleGeneratorCount,
	snapshotWorkloadEvidence,
	toAllocatorReliefTelemetry,
	validateScaleCampaignConfig,
	verifyWarmupDrains,
	WorkloadDrains,
	warmupReceipt,
	warmupSessionsPerServer,
	warmupWorkloadPerServer,
	windowsTreeSignal,
	workloadArtifactFields,
} from "./distributed-scale.ts";
import {
	buildIsolatedRssTelemetry,
	type IsolatedRssSample,
	parseProcessRssMb,
} from "./isolated-rss-wrapper.ts";
import {
	type CycleSample,
	checkCyclePayload,
	evaluateCycleRepeat,
	readCycleStream,
	verifyCycleTasks,
} from "./rss-cycle-repeat.ts";
import { latencyEvidence, portLatency } from "./scale-latency.ts";

const TEMP_ROOTS: string[] = [];
const expectedHostCap = process.platform === "linux" ? 13.1 : 6.1;

afterEach(() => {
	for (const root of TEMP_ROOTS.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

const ZERO_GAUGES: FinalGauges = {
	sessionsActive: 0,
	sessionTasksActive: 0,
	streamTasksActive: 0,
	handshakesInFlight: 0,
	streamsActive: 0,
	queuedBytesGlobal: 0,
	rateLimitedCount: 0,
	limitExceededCount: 0,
};

async function scaleSource() {
	const ts = await import("typescript");
	const file = new URL("./distributed-scale.ts", import.meta.url);
	const text = readFileSync(file, "utf8");
	const tree = ts.createSourceFile(
		file.pathname,
		text,
		ts.ScriptTarget.Latest,
		true,
	);
	const declaration = (name: string) => {
		const fn = tree.statements.find(
			(node) => ts.isFunctionDeclaration(node) && node.name?.text === name,
		);
		if (!fn) throw new Error("missing campaign declaration " + name);
		return fn.getText(tree).replace(/^export /, "");
	};
	const moduleText = text.replace(
		/from "(\.\.?\/[^"]+)"/g,
		(_, spec) => "from " + JSON.stringify(new URL(spec, file).href),
	);
	return { declaration, moduleText };
}

// Exercise the real control flow, including nested callbacks and finally.
// Give copied declarations lexical test doubles in a temporary module. The
// production module never accepts a test switch or a dependency override.
async function campaignFixture() {
	const { declaration, moduleText } = await scaleSource();
	const dir = mkdtempSync(join(tmpdir(), "scale-wiring-"));
	TEMP_ROOTS.push(dir);
	const path = join(dir, "campaign.ts");
	writeFileSync(
		path,
		moduleText +
			`
        export function comparator(getMemorySample, releaseNativeMemory, Bun) {
            ${declaration("sampleComparatorMemory")}
            return sampleComparatorMemory();
        }
        const RealDrains = WorkloadDrains;
        export function campaign({seal, Bun, crypto, ensureClientBinary, generateLocalhostCert, createServer,
            runCommandWithBoundedOutput, checkPrimary, sampleComparatorMemory, getMemorySample,
            runOverloadPhase, closeCampaignServer, runProbeStreamHandlers, exerciseServerStreamProbe,
            echoProbeAndDrain, drainSessionStreamsBeforeDeadline, drainSessionDatagramsBeforeDeadline}) {
            class WorkloadDrains extends RealDrains {
                sealAndWait(ms) {
                    return super.sealAndWait(seal?.(ms) ?? ms);
                }
            }
            ${declaration("runLoadClient")}
            ${declaration("warmNativeServerForRssBaseline")}
            ${declaration("runOneCampaign")}
            return runOneCampaign;
        }
        export function launches({Bun, crypto, ensureClientBinary, generateLocalhostCert, createServer,
            runCommandWithBoundedOutput, checkPrimary, sampleComparatorMemory, getMemorySample,
            closeCampaignServer, runProbeStreamHandlers, echoProbeAndDrain,
            drainSessionStreamsBeforeDeadline, drainSessionDatagramsBeforeDeadline}) {
            ${declaration("runLoadClient")}
            ${declaration("warmNativeServerForRssBaseline")}
            ${declaration("runOverloadPhase")}
            ${declaration("runOneCampaign")}
            return runOneCampaign;
        }
        export function isolatedPipes(spawn, reapPipeHolders) {
            const terminateProcessTree = () => { throw new Error("unexpected simulated process termination"); };
            ${declaration("runCommandWithBoundedOutput")}
            return runCommandWithBoundedOutput;
        }
        export function supervisor(awaitTerminatedChild) {
            ${declaration("runCommandWithBoundedOutput")}
            return runCommandWithBoundedOutput;
        }
    `,
	);
	return (await import(pathToFileURL(path).href)) as {
		comparator(
			read: () => object,
			purge: () => void,
			runtime: object,
		): Promise<object>;
		campaign(
			mocks: object,
		): (config: ScaleCampaignConfig) => Promise<RunSummary>;
		launches(
			mocks: object,
		): (config: ScaleCampaignConfig) => Promise<RunSummary>;
		isolatedPipes(
			spawn: () => object,
			reap: (pid: number) => Promise<boolean>,
		): typeof runCommandWithBoundedOutput;
		supervisor(
			reap: typeof awaitTerminatedChild,
		): typeof runCommandWithBoundedOutput;
	};
}

test("A09 campaign executes workload branches and propagates excess admissions", async () => {
	const fixture = await campaignFixture();
	for (const mode of ["probe", "drain-all", "single-reader"] as const) {
		const events: string[] = [];
		const launches: string[] = [];
		const echoes: number[][] = [];
		const memory = {
			rssMb: 10,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		};
		const steady = {
			...ZERO_GAUGES,
			sessionsActive: 4,
			streamTasksActive: 20,
			sessionTasksActive: 4,
		};
		let admit: () => void;
		let admitLate!: () => void;
		let closes = 0;
		let cleanup = false;
		let rejectSample = 0;
		let certCleanups = 0;
		let rejected = false;
		let blocked: "echo" | "incoming" | "outgoing" | "stream" | "reader" | null =
			null;
		let lateFailure: ReturnType<typeof Promise.withResolvers<void>>;
		const budgets: number[] = [];
		let samples = 0;
		const run = fixture.campaign({
			seal(ms: number) {
				budgets.push(ms);
				return blocked ? 10 : ms;
			},
			crypto: { randomUUID: () => "fixture" },
			Bun: {
				sleep: () => new Promise<void>((resolve) => setImmediate(resolve)),
			},
			generateLocalhostCert: () => ({
				cleanup() {
					certCleanups++;
				},
			}),
			ensureClientBinary: async () => "controlled-client",
			getMemorySample: () => memory,
			sampleComparatorMemory: async () => {
				if (++samples === rejectSample) {
					const readings = [memory, { ...memory, physFootprintMb: 6 }, memory];
					return fixture.comparator(
						() => readings.shift()!,
						() => {},
						{ sleep: async () => {} },
					);
				}
				if (samples === 3) {
					if (cleanup) throw Error("stop before normal close");
					admitLate();
				}
				return memory;
			},
			createServer: ({
				onSession,
			}: {
				onSession: (session: unknown) => void;
			}) => {
				admitLate = () =>
					onSession({
						peer: { ip: "192.0.2.78" },
						close() {
							closes++;
						},
					});
				admit = () =>
					onSession({
						peer: { ip: "192.0.2.77" },
						incomingDatagrams() {
							events.push("reader");
							return {
								[Symbol.asyncIterator]() {
									const items = [new TextEncoder().encode("fixture:0:1:0")];
									return {
										next: async () =>
											items.length
												? { done: false, value: items.shift() }
												: { done: true },
									};
								},
							};
						},
						async sendDatagram(data: Uint8Array) {
							echoes.push([...data]);
							if (blocked === "reader") return lateFailure.promise;
						},
					});
				return {
					address: { port: 4433 },
					metricsSnapshot: () => ZERO_GAUGES,
					close: async () => {},
				};
			},
			checkPrimary: () => {}, // Transcript parsing is tested independently.
			runCommandWithBoundedOutput: async (command: string[]) => {
				const n = command[command.indexOf("--sessions") + 1]!;
				launches.push(n);
				admit();
				return {
					...validConfigClientSummary(),
					stdout:
						"sessions ok=" +
						n +
						" err=0\ndatagrams sent=1 err=0\nstreams opened=1 err=0\n",
				};
			},
			drainSessionDatagramsBeforeDeadline: async (
				_: unknown,
				_deadline: number,
				count: (n: number) => void,
			) => count(1),
			drainSessionStreamsBeforeDeadline: async (
				_: unknown,
				_deadline: number,
				count: () => void,
			) => {
				if (rejected && samples >= 2) throw Error("failed streams");
				if (blocked === "stream" && samples >= 2) return lateFailure.promise;
				count();
			},
			runOverloadPhase: async () => {
				events.push("overload");
				return {
					failures: ["injected overload failure"],
					clientSummaries: [],
					evidence: {
						attemptedSessions: 2,
						acceptedSessions: 1,
						rejectedSessions: 1,
						limitExceededDelta: 1,
						rateLimitedDelta: 0,
						admissionShedCount: 1,
						steadyStateBeforeOverload: steady,
						postOverloadGauges: steady,
						recoveredGauges: steady,
					},
				};
			},
			echoProbeAndDrain: async () => {
				events.push("echo");
				if (rejected) throw Error("failed echo");
				if (blocked === "echo") return lateFailure.promise;
			},
			runProbeStreamHandlers: async () => {
				events.push("incoming");
				if (rejected) throw Error("failed incoming");
				if (blocked === "incoming") return lateFailure.promise;
			},
			exerciseServerStreamProbe: async () => {
				events.push("outgoing");
				if (rejected) throw Error("failed outgoing");
				if (blocked === "outgoing") return lateFailure.promise;
			},
			closeCampaignServer: async () => {
				events.push("close");
				return {};
			},
		});
		const config = {
			...validConfig(),
			workloadMode: mode,
			clientCount: mode === "probe" ? 2 : 1,
		};
		const report = await awaitWithTimeout(
			"controlled campaign",
			run(config),
			5000,
		);
		expect(closes, "close late admission exactly once").toBe(1);
		const late = "server session admitted after workload drain seal";
		expect(
			report.failures.filter((f) => f === late),
			"record late admission",
		).toEqual([late]);
		const finalized = [...report.failures];
		admitLate();
		expect(closes, "late callback reached after evidence").toBe(2);
		expect(report.failures, "immutable failure snapshot").toEqual(finalized);
		expect(launches, "supervised warmup and primary session counts").toEqual(
			mode === "probe" ? ["1", "2", "2"] : ["1", "4"],
		);
		expect(
			report.sourceIdentityProof.identities,
			"use observed session peer",
		).toEqual(["192.0.2.77"]);
		expect(
			report.sourceIdentityCount,
			"one identity despite four requested sessions",
		).toBe(1);
		expect(
			events.filter((e) => e === "overload"),
			"one actual excess phase",
		).toEqual(["overload"]);
		expect(report.failures, "propagate overload runner failures").toContain(
			"injected overload failure",
		);
		expect(report.failures, "evaluate over-cap attempts").toContain(
			"overload phase admitted sessions beyond the configured cap",
		);
		expect(
			events.filter((e) => e === "close"),
			"normal close exactly once",
		).toEqual(["close"]);
		expect(
			events.filter((e) => e !== "overload" && e !== "close"),
			"campaign handlers for " + mode,
		).toEqual(
			mode === "probe"
				? ["echo", "incoming", "echo", "incoming"]
				: mode === "drain-all"
					? ["echo", "outgoing"]
					: ["reader", "outgoing"],
		);
		expect(echoes, "single-reader sends the actual input").toEqual(
			mode === "single-reader"
				? [[...new TextEncoder().encode("fixture:0:1:0")]]
				: [],
		);
		expect(report.serverDatagramErrors, "healthy datagram handler").toBe(0);
		expect(report.serverStreamErrors, "healthy stream handler").toBe(0);
		const timeout = "server workload drains did not settle within 5000ms";
		expect(report.failures, "completed drains").not.toContain(timeout);
		rejected = true;
		samples = 0;
		const bad = await awaitWithTimeout("rejected campaign", run(config), 5000);
		const expected =
			mode === "probe"
				? [
						"server datagram exercise failed on port 4433: failed echo",
						"server stream probe failed on port 4433: failed incoming",
						"server datagram exercise failed on port 4433: failed echo",
						"server stream probe failed on port 4433: failed incoming",
					]
				: [
						"server stream drain failed on port 4433: failed streams",
						"server stream exercise failed on port 4433: failed outgoing",
						...(mode === "drain-all"
							? ["server datagram exercise failed on port 4433: failed echo"]
							: []),
					];
		expect(
			bad.failures.filter((f) => f.includes("failed on port")).sort(),
			"all rejected handlers attributed",
		).toEqual(expected.sort());
		expect(bad.serverDatagramErrors, "count rejected echoes").toBe(
			mode === "probe" ? 2 : mode === "drain-all" ? 1 : 0,
		);
		expect(bad.serverStreamErrors, "count rejected streams").toBe(2);
		expect(bad.failures, "rejected tasks completed").not.toContain(timeout);
		rejected = false;
		// Hold one branch at a time. A second pending branch could conceal
		// missing registration of the first one.
		const branches =
			mode === "probe"
				? (["echo", "incoming"] as const)
				: mode === "drain-all"
					? (["outgoing", "stream", "echo"] as const)
					: (["outgoing", "stream", "reader"] as const);
		for (const [index, branch] of branches.entries()) {
			samples = 0;
			lateFailure = Promise.withResolvers<void>();
			blocked = branch;
			try {
				const timed = await awaitWithTimeout(
					"blocked campaign",
					run(config),
					2000,
				);
				expect(budgets, "one absolute drain budget per campaign").toEqual(
					Array(index + 3).fill(5000),
				);
				expect(
					timed.failures.filter((f) => f === timeout),
					"pending task blocks evidence " + mode + "/" + branch,
				).toEqual([timeout]);
				const snapshot = [...timed.failures];
				lateFailure.reject(new Error("delayed failure"));
				await Bun.sleep(1);
				expect(timed.serverStreamErrors, "exclude late stream failure").toBe(0);
				expect(timed.failures, "timeout survives late rejection").toEqual(
					snapshot,
				);
				expect(
					timed.serverDatagramErrors,
					"late failure excluded from completed snapshot",
				).toBe(0);
			} finally {
				lateFailure.resolve();
				blocked = null;
			}
		}
		if (mode === "probe") {
			events.length = 0;
			cleanup = true;
			samples = 0;
			await expect(
				awaitWithTimeout("controlled cleanup", run(config), 5000),
			).rejects.toThrow("stop before normal close");
			expect(
				events.filter((e) => e === "close"),
				"exceptional close exactly once",
			).toEqual(["close"]);
			for (const position of [1, 3]) {
				rejectSample = position;
				cleanup = false;
				events.length = 0;
				certCleanups = 0;
				samples = 0;
				await expect(
					awaitWithTimeout("invalid comparator cleanup", run(config), 5000),
				).rejects.toThrow("mixed charged-memory sources");
				expect(certCleanups, "certificate cleanup at reading " + position).toBe(
					1,
				);
				expect(
					events.filter((e) => e === "close"),
					"server cleanup at reading " + position,
				).toEqual(position === 1 ? [] : ["close"]);
			}
		}
	}
}, 15000);

describe("Task 14 distributed scale evidence", () => {
	test("parses bounded process RSS samples and records exit telemetry", () => {
		expect(parseProcessRssMb("  61440\n")).toBe(60);
		expect(parseProcessRssMb("  PID RSS\n")).toBeNull();

		const samples: IsolatedRssSample[] = [
			{ atMs: 100, rssMb: 42.5 },
			{ atMs: 250, rssMb: 57.25 },
			{ atMs: 400, rssMb: 51 },
		];
		expect(
			buildIsolatedRssTelemetry(samples, {
				exitCode: 0,
				exitSignal: null,
				exitedWithinMs: 875,
			}),
		).toEqual({
			lastSampleRssMb: 51,
			peakRssMb: 57.25,
			sampleCount: 3,
			exitCode: 0,
			exitSignal: null,
			exitedWithinMs: 875,
		});
	});

	test("records the selected native transport policy for memory evidence", () => {
		const policy = nativeTransportPolicySnapshot();

		expect(policy.streamReceiveWindowBytes).toBe(262_144);
		expect(policy.receiveWindowBytes).toBe(2 * 1024 * 1024);
		expect(policy.sendWindowBytes).toBe(2 * 1024 * 1024);
		expect(policy.datagramReceiveBufferBytes).toBe(256 * 1024);
		expect(policy.maxDatagramSizeBytes).toBe(1200);
		expect(policy.revision).toBe(
			process.env.LOAD_SCALE_TRANSPORT_POLICY_REVISION?.trim() ||
				"native-h1a-flow-control-h1b-datagram-rx256k-tx64k",
		);
		expect(policy.datagramSendBufferBytes).toBe(64 * 1024);
		expect(policy.datagramChannelCapacity).toBe(2048);
		expect(policy.datagramChannelPolicy).toBe("fixed-h2-candidate-disproved");
	});

	test("validate all comparator readings before selection", async () => {
		const { comparator } = await campaignFixture();
		const sample = {
			rssMb: 10.25,
			heapUsedMb: 0,
			externalMb: 1.75,
			arrayBuffersMb: 0,
			physFootprintMb: 4.5,
		};
		const lower = { ...sample, rssMb: 9.75, physFootprintMb: 4.25 };
		const input = {
			coldStart: sample,
			serviceReady: sample,
			preClose: sample,
			postClose: lower,
			peak: sample,
		};
		const result = buildMemoryTelemetry(input);
		expect(
			result.serviceReadyToPostCloseDeltaMb,
			"signed fractional recovery",
		).toBe(-0.25);
		expect(
			result.coldStartDiagnostic.deltaMb,
			"signed fractional cold diagnostic",
		).toBe(-0.25);
		for (const key of Object.keys(sample)) {
			for (const invalid of [
				-0.125,
				NaN,
				Infinity,
				Number.MAX_SAFE_INTEGER / 1048576 + 1,
			]) {
				const bad = { ...sample, [key]: invalid };
				expect(
					() => buildMemoryTelemetry({ ...input, preClose: bad }),
					"invalid phase " + key + " " + invalid,
				).toThrow("invalid memory reading: " + key);
			}
		}
		expect(
			() => buildMemoryTelemetry({ ...input, peak: { ...sample, rssMb: -1 } }),
			"validate independent peak RSS",
		).toThrow("invalid memory reading: rssMb");
		const rows = [lower, sample, { ...sample, physFootprintMb: Infinity }];
		await expect(
			comparator(
				() => rows.shift()!,
				() => {},
				{ sleep: async () => {} },
			),
			"invalid nonmedian reading",
		).rejects.toThrow("invalid memory reading: physFootprintMb");
	});

	test("reject mixed charge across comparator phases", () => {
		const plain = {
			rssMb: 100,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		};
		const charged = { ...plain, physFootprintMb: 35 };
		const peak = { ...plain, rssMb: 150 };
		const post = { ...plain, rssMb: 140, physFootprintMb: 50 };
		const input = {
			coldStart: charged,
			serviceReady: charged,
			preClose: charged,
			postClose: post,
			peak,
		};
		expect(
			buildMemoryTelemetry(input).serviceReadyRecoveryRatio,
			"charged recovery ignores raw peak source",
		).toBe(1.4286);
		for (const phase of [
			"coldStart",
			"serviceReady",
			"preClose",
			"postClose",
		]) {
			expect(
				() => buildMemoryTelemetry({ ...input, [phase]: plain }),
				"mixed charge rejected at " + phase,
			).toThrow("mixed charged-memory sources");
		}
		expect(
			() =>
				buildMemoryTelemetry({
					...input,
					coldStart: plain,
					serviceReady: plain,
				}),
			"reject false half-baseline recovery",
		).toThrow("mixed charged-memory sources");
	});

	test("reject mixed charge before choosing the median", async () => {
		const { comparator } = await campaignFixture();
		const read = (rssMb: number, physFootprintMb?: number) => ({
			rssMb,
			physFootprintMb,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		});
		const run = (values: object[]) => {
			const calls: (string | number)[] = [];
			const result = comparator(
				() => {
					calls.push("read");
					return values.shift()!;
				},
				() => calls.push("purge"),
				{
					gc: () => calls.push("gc"),
					sleep: async (ms: number) => {
						calls.push(ms);
					},
				},
			);
			return { calls, result };
		};
		const charged = run([read(90, 40), read(100, 30), read(80, 35)]);
		expect(await charged.result, "median by charged memory").toEqual(
			read(80, 35),
		);
		for (const values of [
			[read(90, 40), read(80, 35), read(100, 30)],
			[read(100, 30), read(90, 40), read(80, 35)],
			[read(100, 30), read(80, 35), read(90, 40)],
			[read(80, 35), read(90, 40), read(100, 30)],
			[read(80, 35), read(100, 30), read(90, 40)],
		]) {
			expect(
				await run(values).result,
				"median by charged memory in order " +
					values.map((v) => (v as { rssMb: number }).rssMb).join(","),
			).toEqual(read(80, 35));
		}
		expect(charged.calls, "unchanged comparator cadence").toEqual([
			"purge",
			"gc",
			200,
			"read",
			100,
			"read",
			100,
			"read",
		]);
		for (const values of [
			[90, 100, 80],
			[90, 80, 100],
			[100, 90, 80],
			[100, 80, 90],
			[80, 90, 100],
			[80, 100, 90],
		]) {
			expect(
				await run(values.map((rss) => read(rss))).result,
				"RSS fallback median in order " + values.join(","),
			).toEqual(read(90));
		}
		for (let i = 0; i < 3; i++) {
			const values = [read(90, 40), read(100, 30), read(80, 35)];
			values[i] = read(110);
			await expect(
				run(values).result,
				"reject mixed median at " + i,
			).rejects.toThrow("mixed charged-memory sources");
		}
	});

	test("records dual RSS baselines and makes service-ready authoritative", () => {
		const coldStart = {
			rssMb: 43.3,
			heapUsedMb: 8,
			externalMb: 1,
			arrayBuffersMb: 0.1,
		};
		const serviceReady = {
			rssMb: 54.25,
			heapUsedMb: 9,
			externalMb: 1.2,
			arrayBuffersMb: 0.2,
		};
		const peak = {
			rssMb: 59.4,
			heapUsedMb: 10,
			externalMb: 1.4,
			arrayBuffersMb: 0.3,
		};
		const preClose = {
			rssMb: 59.1,
			heapUsedMb: 9.8,
			externalMb: 1.3,
			arrayBuffersMb: 0.25,
		};
		const postClose = {
			rssMb: 54.3,
			heapUsedMb: 9.1,
			externalMb: 1.2,
			arrayBuffersMb: 0.2,
		};

		expect(
			buildMemoryTelemetry({
				coldStart,
				serviceReady,
				peak,
				preClose,
				postClose,
				warmup: {
					kind: "same-process-native-server-create-close",
					serverWarmupCycles: 1,
					serversWarmed: 1,
					sameProcess: true,
					streamStackWarmed: false,
					streamWarmupSessions: 0,
					streamWarmupStreamsOpened: 0,
					datagramStackWarmed: false,
					datagramWarmupSessions: 0,
					datagramWarmupDatagramsReceived: 0,
					nativeClientPrewarmed: false,
					allocatorReliefApplied: false,
					processRestarted: false,
				},
			}),
		).toEqual({
			coldStart,
			serviceReady,
			recoveryBaseline: serviceReady,
			peak,
			preClose,
			postClose,
			coldStartRssMb: 43.3,
			serviceReadyRssMb: 54.25,
			finalRssMb: 54.3,
			coldStartRecoveryRatio: 1.254,
			serviceReadyRecoveryRatio: 1.0009,
			coldStartRecoveryRatioRss: 1.254,
			serviceReadyRecoveryRatioRss: 1.0009,
			chargedMetric: "rss-fallback",
			coldToServiceReadyDeltaMb: 10.95,
			serviceReadyToPostCloseDeltaMb: 0.05,
			allocatorRelief: [],
			warmup: {
				kind: "same-process-native-server-create-close",
				serverWarmupCycles: 1,
				serversWarmed: 1,
				sameProcess: true,
				streamStackWarmed: false,
				streamWarmupSessions: 0,
				streamWarmupStreamsOpened: 0,
				datagramStackWarmed: false,
				datagramWarmupSessions: 0,
				datagramWarmupDatagramsReceived: 0,
				nativeClientPrewarmed: false,
				allocatorReliefApplied: false,
				processRestarted: false,
			},
			// An 11 MB delta lands under the Linux cap but over the macOS one, so
			// the verdict this fixture expects is whatever the host platform's
			// pre-registered cap says.
			coldStartDiagnostic: {
				status: expectedHostCap >= 11 ? "pass" : "review-required",
				deltaMb: 11,
				capMb: expectedHostCap,
				ratio: 1.254,
				threshold: 1.25,
				reason:
					expectedHostCap >= 11
						? "cold-start residency delta stayed within the pre-registered platform-floor cap"
						: "cold-start residency delta exceeded the pre-registered platform-floor cap and requires explicit release review",
			},
		});
	});

	test("cold diagnostic passes on the delta cap and uses footprint when present", () => {
		const withFp = (rssMb: number, physFootprintMb: number) => ({
			rssMb,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
			physFootprintMb,
		});
		const memory = buildMemoryTelemetry({
			coldStart: withFp(48, 19),
			serviceReady: withFp(57, 20.5),
			peak: withFp(113, 60),
			preClose: withFp(110, 40),
			postClose: withFp(114, 24),
		});
		// Authoritative ratios use charged memory; rss ratios stay disclosed.
		expect(memory.chargedMetric).toBe(
			process.platform === "linux" ? "smaps-lazyfree" : "phys-footprint",
		);
		expect(memory.serviceReadyRecoveryRatio).toBe(
			Number((24 / 20.5).toFixed(4)),
		);
		expect(memory.serviceReadyRecoveryRatioRss).toBe(
			Number((114 / 57).toFixed(4)),
		);
		expect(memory.coldStartDiagnostic.status).toBe("pass");
		expect(memory.coldStartDiagnostic.deltaMb).toBe(5);
		expect(memory.coldStartDiagnostic.capMb).toBe(expectedHostCap);
	});

	test("cold residency cap is pre-registered per platform", () => {
		expect(coldResidencyDeltaCapMb()).toBe(expectedHostCap);
		expect(coldResidencyDeltaCapMb("darwin")).toBe(6.1);
		expect(coldResidencyDeltaCapMb("linux")).toBe(13.1);
		// Unmeasured platforms are judged by the tightest registered cap rather
		// than inheriting Linux's demand-paged-text allowance.
		expect(coldResidencyDeltaCapMb("win32")).toBe(6.1);
		expect(coldResidencyDeltaCapMb("freebsd")).toBe(6.1);
	});

	test("cold diagnostic flags a delta just over the host platform cap", () => {
		const cap = expectedHostCap;
		const withFp = (physFootprintMb: number) => ({
			rssMb: physFootprintMb * 2,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
			physFootprintMb,
		});
		const diagnose = (deltaMb: number) =>
			buildMemoryTelemetry({
				coldStart: withFp(20),
				serviceReady: withFp(21),
				peak: withFp(60),
				preClose: withFp(40),
				postClose: withFp(20 + deltaMb),
			}).coldStartDiagnostic.status;

		expect(diagnose(cap)).toBe("pass");
		expect(diagnose(cap + 0.1)).toBe("review-required");
	});

	test("sizes the RSS warmup independently of the campaign session count", () => {
		expect(warmupSessionsPerServer()).toBe(1);
		expect(warmupWorkloadPerServer()).toEqual({
			sessions: 1,
			streamsPerSec: 1,
			datagramsPerSec: 1,
		});
		expect(plannedWarmupSessions({ ...validConfig(), sessions: 4 })).toBe(
			plannedWarmupSessions({ ...validConfig(), sessions: 200 }),
		);
		expect(plannedWarmupSessions({ ...validConfig(), sessions: 200 })).toBe(
			validConfig().serverCount,
		);

		expect(
			plannedWarmupSessions({
				...validConfig(),
				sessions: 10000,
				serverCount: 2,
			}),
			"one warmup session per server even at scale",
		).toBe(2);
	});

	test("records real allocator relief diagnostics instead of a hard-coded stub", () => {
		const sample = {
			rssMb: 50,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		};
		const applied = toAllocatorReliefTelemetry("campaign", {
			allocatorRelief: {
				platform: "darwin",
				applied: true,
				reportedBytesReleased: 1024,
			},
		});
		expect(applied).toEqual({
			scope: "campaign",
			platform: "darwin",
			applied: true,
			reportedBytesReleased: 1024,
			refusedReason: null,
		});
		expect(toAllocatorReliefTelemetry("warmup", undefined)).toBeNull();

		const memory = buildMemoryTelemetry({
			coldStart: sample,
			serviceReady: sample,
			peak: sample,
			preClose: sample,
			postClose: sample,
			allocatorRelief: applied ? [applied] : [],
		});
		expect(
			memory.warmup.allocatorReliefApplied,
			"campaign alone cannot establish warmup relief",
		).toBe(false);
		expect(memory.allocatorRelief).toEqual([
			{
				scope: "campaign",
				platform: "darwin",
				applied: true,
				reportedBytesReleased: 1024,
				refusedReason: null,
			},
		]);

		const refused = buildMemoryTelemetry({
			coldStart: sample,
			serviceReady: sample,
			peak: sample,
			preClose: sample,
			postClose: sample,
			allocatorRelief: [
				{
					scope: "campaign",
					platform: "linux",
					applied: false,
					reportedBytesReleased: null,
					refusedReason: "unsupported-allocator",
				},
			],
		});
		expect(refused.warmup.allocatorReliefApplied).toBe(false);
		const yes = memory.allocatorRelief[0]!;
		const no = refused.allocatorRelief[0]!;
		const warm = { ...yes, scope: "warmup" as const };
		const check = (...allocatorRelief: typeof memory.allocatorRelief) =>
			buildMemoryTelemetry({
				coldStart: sample,
				serviceReady: sample,
				peak: sample,
				preClose: sample,
				postClose: sample,
				warmup: {
					...memory.warmup,
					kind: "same-process-native-server-create-close",
					sameProcess: true,
					serverWarmupCycles: 1,
					serversWarmed: 2,
				},
				allocatorRelief,
			}).warmup.allocatorReliefApplied;
		expect(
			check(warm, warm, no),
			"campaign refusal does not erase warmup relief",
		).toBe(true);
		expect(check(warm, yes), "one missing warmup close").toBe(false);
		expect(
			check(warm, { ...no, scope: "warmup" }, yes),
			"every warmup must succeed",
		).toBe(false);
		expect(check(warm, warm, warm), "extra warmup report").toBe(false);
	});

	test("derives the cold-start diagnostic threshold from the configured recovery ratio", () => {
		const sample = (rssMb: number) => ({
			rssMb,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		});
		// Sized off the host platform's cap so the over-cap case stays over it
		// wherever the suite runs.
		const overCapDelta = expectedHostCap + 1;
		const input = {
			coldStart: sample(40),
			serviceReady: sample(50),
			peak: sample(60),
			preClose: sample(58),
			postClose: sample(40 + overCapDelta),
		};

		expect(coldStartDiagnosticThreshold({ maxRecoveryRssRatio: 1.4 })).toBe(
			1.4,
		);
		expect(
			coldStartDiagnosticThreshold({ maxRecoveryRssRatio: Number.NaN }),
		).toBe(1.25);

		// The recorded informational threshold derives from config; the
		// pass/review verdict itself is decided by the pre-registered
		// residency-delta cap, never by the ratio threshold.
		const strict = buildMemoryTelemetry(input);
		expect(strict.coldStartDiagnostic.threshold).toBe(1.25);
		expect(strict.coldStartDiagnostic.deltaMb).toBe(overCapDelta);
		expect(strict.coldStartDiagnostic.status).toBe("review-required");

		const relaxed = buildMemoryTelemetry({
			...input,
			coldStartDiagnosticThreshold: 1.4,
		});
		expect(relaxed.coldStartDiagnostic.threshold).toBe(1.4);
		expect(relaxed.coldStartDiagnostic.status).toBe("review-required");

		const withinCap = buildMemoryTelemetry({
			...input,
			postClose: sample(45),
		});
		expect(withinCap.coldStartDiagnostic.deltaMb).toBe(5);
		expect(withinCap.coldStartDiagnostic.status).toBe("pass");
	});

	test("fails when the warmup baseline grows with campaign session count", () => {
		expect(
			assertWarmupNotLoaded([
				{ sessions: 4, coldToServiceReadyDeltaMb: 2.1 },
				{ sessions: 4, coldToServiceReadyDeltaMb: 2.5 },
				{ sessions: 200, coldToServiceReadyDeltaMb: 2.9 },
				{ sessions: 200, coldToServiceReadyDeltaMb: 3.1 },
			]),
		).toEqual([]);

		expect(
			assertWarmupNotLoaded([
				{ sessions: 4, coldToServiceReadyDeltaMb: 2.0 },
				{ sessions: 200, coldToServiceReadyDeltaMb: 10.5 },
			]),
		).toEqual([
			"warmup baseline scales with campaign size: coldToServiceReadyDeltaMb median 2.000MB at 4 sessions vs 10.500MB at 200 sessions (delta 8.500MB exceeds 1.000MB tolerance)",
		]);

		expect(
			assertWarmupNotLoaded([{ sessions: 4, coldToServiceReadyDeltaMb: 2 }]),
		).toEqual([
			"warmup baseline scaling guard needs coldToServiceReadyDeltaMb samples from at least two session counts",
		]);
	});

	test("warmup evidence requires both reference counts and valid signed measurements", () => {
		const sample = (sessions: number, coldToServiceReadyDeltaMb: number) => ({
			sessions,
			coldToServiceReadyDeltaMb,
		});
		const pair = [sample(4, -0.5), sample(200, 0.5)];
		expect(assertWarmupNotLoaded(pair), "inclusive signed spread").toEqual([]);
		for (const sessions of [4, 200])
			expect(
				assertWarmupNotLoaded([sample(sessions, 0), sample(20, 0)]),
				"both reference counts required",
			).toEqual([
				"warmup baseline requires both 4-session and 200-session samples",
			]);
		for (const sessions of [0, -1, 1.5, NaN, Infinity, 2 ** 53])
			expect(
				assertWarmupNotLoaded([...pair, sample(sessions, 0)]),
				"reject invalid campaign count",
			).toEqual(["warmup sessions must be a positive safe integer"]);
		for (const delta of [NaN, Infinity, -Infinity])
			expect(
				assertWarmupNotLoaded([...pair, sample(4, delta)]),
				"reject nonfinite warmup observation",
			).toEqual(["warmup coldToServiceReadyDeltaMb must be finite"]);
		for (const tolerance of [-0.01, NaN, Infinity, 1 + Number.EPSILON])
			expect(
				assertWarmupNotLoaded(pair, tolerance),
				"do not relax warmup tolerance",
			).toEqual(["warmup baseline tolerance must be between 0 and 1 MiB"]);
		expect(
			assertWarmupNotLoaded([sample(4, -1), sample(200, -1)], 0),
			"identical medians at zero tolerance",
		).toEqual([]);
		expect(
			assertWarmupNotLoaded(pair, 0.5),
			"stricter warmup tolerance",
		).toEqual([
			"warmup baseline scales with campaign size: coldToServiceReadyDeltaMb median -0.500MB at 4 sessions vs 0.500MB at 200 sessions (delta 1.000MB exceeds 0.500MB tolerance)",
		]);
	});

	test("warmup medians resist ordering and compare the entire spread", () => {
		const samples = (sessions: number, ...values: number[]) =>
			values.map((coldToServiceReadyDeltaMb) => ({
				sessions,
				coldToServiceReadyDeltaMb,
			}));
		// Medians 2 and 3. Neither the first readings nor the means qualify.
		const rows = [...samples(4, 30, 1, 2), ...samples(200, 4, 0, 9, 2)];
		expect(assertWarmupNotLoaded(rows), "use sorted cohort medians").toEqual(
			[],
		);
		expect(
			assertWarmupNotLoaded([...rows].reverse()),
			"warmup verdict independent of order",
		).toEqual([]);
		expect(
			assertWarmupNotLoaded([...rows, ...samples(20, 0.5)]),
			"compare additional cohort with both required medians",
		).toEqual([
			"warmup baseline scales with campaign size: coldToServiceReadyDeltaMb median 0.500MB at 20 sessions vs 3.000MB at 200 sessions (delta 2.500MB exceeds 1.000MB tolerance)",
		]);
		expect(
			assertWarmupNotLoaded([
				...samples(4, 3.125, 0, 7, 3),
				...samples(200, 2),
			]),
			"reverse growth beyond tolerance",
		).toEqual([
			"warmup baseline scales with campaign size: coldToServiceReadyDeltaMb median 2.000MB at 200 sessions vs 3.063MB at 4 sessions (delta 1.063MB exceeds 1.000MB tolerance)",
		]);
		expect(
			assertWarmupNotLoaded([
				...samples(4, Number.MAX_VALUE, Number.MAX_VALUE),
				...samples(200, Number.MAX_VALUE),
			]),
			"finite midpoint remains representable",
		).toEqual([]);
	});

	test("aggregates owner-scoped native residency counters without hiding availability", () => {
		expect(
			buildNativeOwnerTelemetry(
				[
					{
						nativeSessionRegistryEntries: 2,
						nativeTrackedTasks: 4,
						nativeRateLimitEntries: 6,
						nativeBidiHandlesLive: 8,
						nativeUniSendHandlesLive: 10,
						nativeUniRecvHandlesLive: 12,
					},
					{
						nativeSessionRegistryEntries: 1,
						nativeTrackedTasks: 3,
						nativeRateLimitEntries: 5,
						nativeBidiHandlesLive: 7,
						nativeUniSendHandlesLive: 9,
						nativeUniRecvHandlesLive: 11,
					},
				],
				[
					{
						nativeSessionRegistryEntries: 0,
						nativeTrackedTasks: 0,
						nativeRateLimitEntries: 0,
						nativeBidiHandlesLive: 0,
						nativeUniSendHandlesLive: 0,
						nativeUniRecvHandlesLive: 0,
					},
				],
			),
		).toEqual({
			preClose: {
				available: true,
				sessionRegistryEntries: 3,
				trackedTasks: 7,
				rateLimitEntries: 11,
				bidiHandlesLive: 15,
				uniSendHandlesLive: 19,
				uniRecvHandlesLive: 23,
			},
			postClose: {
				available: true,
				sessionRegistryEntries: 0,
				trackedTasks: 0,
				rateLimitEntries: 0,
				bidiHandlesLive: 0,
				uniSendHandlesLive: 0,
				uniRecvHandlesLive: 0,
			},
		});
		expect(
			buildNativeOwnerTelemetry(
				[
					{
						nativeSessionRegistryEntries: 1,
						nativeTrackedTasks: 1,
						nativeRateLimitEntries: 1,
						nativeBidiHandlesLive: 1,
						nativeUniSendHandlesLive: 1,
						nativeUniRecvHandlesLive: 1,
					},
				],
				[{}],
			).postClose.available,
		).toBe(false);
	});

	test("A09 native probe callbacks follow successful sends and opens on the correct port", async () => {
		const cert = generateLocalhostCert();
		const sessions = [
			Promise.withResolvers<ServerSession>(),
			Promise.withResolvers<ServerSession>(),
		];
		const servers: ReturnType<typeof createServer>[] = [];
		try {
			for (const pending of sessions)
				servers.push(
					createServer({
						host: "127.0.0.1",
						port: 0,
						tls: { certPem: cert.certPem, keyPem: cert.keyPem },
						onSession(session) {
							pending.resolve(session);
						},
					}),
				);
			const ports = servers.map((s) => s.address.port);
			function counts() {
				const snapshots = servers.map((s) => s.metricsSnapshot());
				return (["datagramEnqueueLatency", "streamOpenLatency"] as const).map(
					(field) =>
						portLatency(
							ports,
							snapshots.map((m) => m[field]),
						).evidence.map((e) => [
							e.port,
							e.status,
							"count" in e ? e.count : null,
						]),
				);
			}
			const expected = (
				a: number,
				b: number,
			): ReturnType<typeof counts>[number] => [
				[ports[0], a ? "observed" : "empty", a],
				[ports[1], b ? "observed" : "empty", b],
			];
			expect(counts()).toEqual([expected(0, 0), expected(0, 0)]);
			for (const [i, port] of ports.entries()) {
				const client = await awaitWithTimeout(
					"probe connect",
					connect(`https://127.0.0.1:${port}`, {
						tls: { insecureSkipVerify: true },
					}),
					5000,
				);
				try {
					const session = await awaitWithTimeout(
						"probe admission",
						sessions[i]!.promise,
						5000,
					);
					const payload = new Uint8Array([9, i, 7]);
					const echoes: number[] = [];
					const received: number[] = [];
					const drain = echoProbeAndDrain(
						session,
						Date.now() + 2000,
						(n) => received.push(n),
						(n) => echoes.push(n),
					);
					void drain.catch(() => {});
					await awaitWithTimeout(
						"fixture datagram",
						client.sendDatagram(payload),
						2000,
					);
					const echo = await nextWithTimeout(
						client.incomingDatagrams()[Symbol.asyncIterator](),
						2000,
						"echo",
					);
					expect(echo.value).toEqual(payload);
					const opens: string[] = [];
					await awaitWithTimeout(
						"stream probe",
						exerciseServerStreamProbe(
							session,
							payload,
							() => {
								opens.push("bidi");
								expect(sessionPortSnapshot().streamOpenLatency?.count).toBe(1);
							},
							() => {
								opens.push("uni");
								expect(sessionPortSnapshot().streamOpenLatency?.count).toBe(2);
							},
						),
						5000,
					);
					function sessionPortSnapshot() {
						return servers[i]!.metricsSnapshot();
					}
					expect(opens, "A09 successful stream opens").toEqual(["bidi", "uni"]);
					expect(counts(), "A09 per-port server observations").toEqual([
						expected(1, i),
						expected(2, 2 * i),
					]);
					client.close();
					await awaitWithTimeout("probe drain", drain, 3000);
					expect(received).toEqual([1]);
					expect(echoes, "A09 successful datagram echo").toEqual([0]);
				} finally {
					client.close();
				}
			}
		} finally {
			try {
				await Promise.all(servers.map((s) => closeCampaignServer(s)));
			} finally {
				cert.cleanup();
			}
		}
	}, 25000);

	test("A09 ordered native setup hands over to discard only after both probe pairs", async () => {
		async function run(bidi: boolean[], uni: number[]) {
			const phase = { handled: 0, bidi: 0, uni: 0, discard: [] as string[] };
			const session = {
				__handleIncomingBidiProbe: async () => bidi.shift() ?? false,
				__handleIncomingUniProbe: async () => uni.shift() ?? 0,
				__enableIncomingBidiDiscard: () =>
					phase.discard.push(`bidi@${phase.handled}`),
				__enableIncomingUniDiscard: () =>
					phase.discard.push(`uni@${phase.handled}`),
			} as unknown as ServerSession;
			const result = await runProbeStreamHandlers(
				session,
				Date.now() + 1000,
				() => phase.handled++,
				() => phase.bidi++,
				() => phase.uni++,
			).then(
				() => "complete",
				(e: Error) => e.message,
			);
			return { result, ...phase };
		}
		expect(await run([true, true], [2, 1]), "A09 ordered setup").toEqual({
			result: "complete",
			handled: 4,
			bidi: 2,
			uni: 1,
			discard: ["bidi@4", "uni@4"],
		});
		expect(await run([true, false], [2, 1]), "A09 missing bidi").toEqual({
			result: "native ordered probe phase incomplete (bidi=false, uni=true)",
			handled: 3,
			bidi: 1,
			uni: 1,
			discard: [],
		});
		expect(await run([true, true], [0]), "A09 missing uni").toEqual({
			result: "native ordered probe phase incomplete (bidi=true, uni=false)",
			handled: 2,
			bidi: 2,
			uni: 0,
			discard: [],
		});
	});

	test("A09 failed sends and opens earn no success credit", async () => {
		const credit: string[] = [];
		const payload = new Uint8Array([42]);
		const fail = async () => {
			throw new Error("refused probe");
		};
		const session = __TESTING__.createNativeServerSessionForTests({
			readDatagramBatch: async () => [payload],
			readDatagram: async () => payload,
			sendDatagram: fail,
		});
		await expect(
			echoProbeAndDrain(
				session,
				Date.now() + 1000,
				() => {},
				() => credit.push("sent"),
			),
		).rejects.toThrow("refused probe");
		expect(credit, "A09 failed datagram").toEqual([]);
		const opens = (s: ServerSession) =>
			exerciseServerStreamProbe(
				s,
				payload,
				() => credit.push("bidi"),
				() => credit.push("uni"),
			);
		await expect(
			opens({ createBidirectionalStream: fail } as unknown as ServerSession),
		).rejects.toThrow("refused probe");
		expect(credit, "A09 failed bidi").toEqual([]);
		const { Writable } = await import("node:stream");
		await expect(
			opens({
				createBidirectionalStream: async () =>
					new Writable({
						write(_chunk, _encoding, done) {
							done();
						},
					}),
				createUnidirectionalStream: fail,
			} as unknown as ServerSession),
		).rejects.toThrow("refused probe");
		expect(credit, "A09 failed uni").toEqual(["bidi"]);
	});

	test("counts identities only from server-observed peer addresses", () => {
		const proof = buildSourceIdentityProof([
			"127.0.0.1",
			"127.0.0.1",
			"10.20.30.40",
		]);

		expect(proof.kind).toBe("server-observed-peer-ip");
		expect(proof.identities).toEqual(["10.20.30.40", "127.0.0.1"]);
		expect(proof.prefixes).toEqual(["10.20.30.0/24", "127.0.0.0/24"]);
		expect(proof.sourceIdentityCount).toBe(2);
	});

	test("deduplicates equivalent IPv6 identities before judging source diversity", () => {
		const loopback = buildSourceIdentityProof([
			"::1",
			"0:0:0:0:0:0:0:1",
			"[::1]",
		]);
		expect(loopback.identities).toEqual(["::1"]);
		expect(loopback.environment).toBe("loopback-only");
		expect(evaluateSourceIdentityProof(loopback, 2)).toContain(
			"server-observed sourceIdentityCount 1 below required 2",
		);
		const external = buildSourceIdentityProof([
			"2001:DB8::1",
			"2001:db8:0:0:0:0:0:1",
			"2001:db8::2",
			"::ffff:10.20.30.40",
			"::ffff:a14:1e28",
			"10.20.30.40",
		]);
		expect(external.identities).toEqual([
			"10.20.30.40",
			"2001:db8::1",
			"2001:db8::2",
		]);
		expect(external.prefixes).toEqual(["10.20.30.0/24", "2001:db8:0:0::/64"]);
		expect(external.sourcePrefixCount).toBe(2);
		expect(evaluateSourceIdentityProof(external, 3)).toEqual([]);
	});
	test("invalid addresses cannot establish an external peer", () => {
		const invalid = buildSourceIdentityProof([
			"",
			"bad-address",
			"999.1.1.1",
			":::::",
			"[::1",
			"::1]",
			"[::1]:80",
			"[127.0.0.1]",
			"fe80::1%lo0",
		]);
		expect(invalid.environment).toBe("none-observed");
		expect(invalid.sourceIdentityCount).toBe(0);
		expect(invalid.sourcePrefixCount).toBe(0);
	});
	test("rejects inconsistent identity evidence and invalid thresholds", () => {
		const proof = buildSourceIdentityProof(["192.0.2.1", "192.0.2.2"]);
		for (const change of [
			{ sourceIdentityCount: 3 },
			{ sourcePrefixCount: 2 },
			{ environment: "none-observed" as const },
			{ prefixes: [] },
			{ identities: ["bad", "peer"] },
			{ kind: "client" as typeof proof.kind },
		]) {
			expect(evaluateSourceIdentityProof({ ...proof, ...change }, 2)).toContain(
				"inconsistent server-observed source identity proof",
			);
		}
		expect(
			evaluateSourceIdentityProof(proof, Number.MAX_SAFE_INTEGER),
			"safe maximum remains a valid threshold",
		).toEqual([
			"server-observed sourceIdentityCount 2 below required 9007199254740991",
		]);
		for (const value of [0, -1, 1.2, NaN, Infinity, 2 ** 53])
			expect(
				evaluateSourceIdentityProof(proof, value),
				"unsafe identity threshold",
			).toContain("invalid minimum source identity count");
	});
	test("marks loopback-only diversity as requiring an external environment", () => {
		const proof = buildSourceIdentityProof(["127.0.0.1", "::1"]);
		const failures = evaluateSourceIdentityProof(proof, 2);

		expect(proof.environment).toBe("loopback-only");
		expect(failures).toContain(
			"server observed 2 loopback-only peer identities; external source addresses are required to prove source diversity",
		);
	});

	test("ramp accounting excludes probes and rejects a connected but underdriven client", () => {
		const config = {
			...validConfig(),
			durationSec: 60,
			datagramsPerSec: 200,
			streamsPerSec: 2,
		};
		const client = {
			...validConfigClientSummary(),
			requestedSessions: 1000,
			okSessions: 1000,
			datagramsSent: 11401000,
			loadStreamsOpened: 114000,
			streamsOpened: 118000,
		};
		expect(rampWorkloadFailures(config, client)).toEqual([]);
		expect(
			rampWorkloadFailures(config, { ...client, datagramsSent: 11400999 }),
		).toEqual([
			"load-client 0 offered 11399999 of 12000000 scheduled datagrams after ramp",
		]);
		expect(
			rampWorkloadFailures(config, { ...client, loadStreamsOpened: 113999 }),
		).toEqual([
			"load-client 0 offered 113999 of 120000 scheduled streams after ramp",
		]);
		expect(
			rampWorkloadFailures(config, { ...client, loadStreamsOpened: undefined }),
			"missing workload stream count",
		).toEqual([
			"load-client 0 offered unknown of 120000 scheduled streams after ramp",
		]);
	});
	test("10k defaults split the 10ms launch cadence across both ports without inventing identities", () => {
		const clientCount = scaleGeneratorCount(10000, 1);
		expect(clientCount).toBe(10);
		const plans = buildMainClientPlans({
			...validConfig(),
			sessions: 10000,
			clientCount,
			serverCount: 2,
		});
		expect(plans.map((p) => p.requestedSessions)).toEqual(Array(10).fill(1000));
		expect(plans.map((p) => p.serverIndex)).toEqual([
			0, 1, 0, 1, 0, 1, 0, 1, 0, 1,
		]);
		expect(new Set(plans.map((p) => p.launch.label)).size).toBe(1);
		expect(scaleGeneratorCount(200, 1)).toBe(1);
		expect(scaleGeneratorCount(10000, 12)).toBe(12);
		expect(scaleGeneratorCount(10000, 2, "4")).toBe(4);
	});

	test("a finished discard can leave the recovery baseline only with all persistent tasks intact", () => {
		const baseline = {
			...ZERO_GAUGES,
			sessionsActive: 20,
			streamTasksActive: 101,
			streamsActive: 1,
			queuedBytesGlobal: 18,
		};
		const recovered = {
			...ZERO_GAUGES,
			sessionsActive: 20,
			streamTasksActive: 100,
			limitExceededCount: 32,
		};
		expect(recoveredToSteadyBaseline(baseline, recovered)).toBe(true);
		for (const change of [
			{ streamTasksActive: 99 },
			{ streamTasksActive: 102 },
			{ streamsActive: 1 },
			{ sessionsActive: 19 },
			{ sessionTasksActive: 1 },
			{ handshakesInFlight: 1 },
			{ queuedBytesGlobal: 19 },
		]) {
			expect(
				recoveredToSteadyBaseline(baseline, { ...recovered, ...change }),
			).toBe(false);
		}
		expect(
			recoveredToSteadyBaseline(
				{ ...baseline, streamTasksActive: 102 },
				recovered,
			),
		).toBe(false);
	});

	test("requires overload rejection counters and recovery to the steady baseline", () => {
		const steady = {
			...ZERO_GAUGES,
			sessionsActive: 10,
			sessionTasksActive: 10,
			streamTasksActive: 50,
		};
		const recovered = {
			...steady,
			limitExceededCount: 3,
		};
		const valid = {
			attemptedSessions: 3,
			acceptedSessions: 0,
			rejectedSessions: 3,
			limitExceededDelta: 3,
			rateLimitedDelta: 0,
			admissionShedCount: 3,
			steadyStateBeforeOverload: steady,
			postOverloadGauges: recovered,
			recoveredGauges: recovered,
			recoveryDurationMs: 10,
		};
		expect(
			evaluateOverloadEvidence(valid),
			"five persistent owners per session",
		).toEqual([]);
		// Equal task counts cannot certify recovery if both snapshots are deficient.
		for (const streamTasksActive of [0, 49, 50.5]) {
			const deficient = { ...steady, streamTasksActive };
			expect(
				recoveredToSteadyBaseline(deficient, deficient),
				"persistent task floor and integral owners",
			).toBe(false);
		}
		expect(
			evaluateOverloadEvidence({
				...valid,
				recoveredGauges: { ...recovered, streamTasksActive: 49 },
			}),
			"recovered sample must retain all owners",
		).toEqual(["overload phase reported an inconsistent recovered sample"]);
		expect(
			evaluateOverloadEvidence({
				...valid,
				postOverloadGauges: { ...recovered, streamTasksActive: 49 },
			}),
			"final sample independently retains all owners",
		).toEqual([
			"overload phase did not recover to its steady-state gauge baseline",
		]);
		expect(
			evaluateOverloadEvidence({
				...valid,
				steadyStateBeforeOverload: {
					...steady,
					streamsActive: 3,
				},
				postOverloadGauges: {
					...recovered,
					streamsActive: 0,
				},
				recoveredGauges: {
					...recovered,
					streamsActive: 0,
				},
			}),
		).toEqual([]);
		expect(
			evaluateOverloadEvidence({
				...valid,
				steadyStateBeforeOverload: {
					...steady,
					streamsActive: 3,
				},
				postOverloadGauges: {
					...recovered,
					streamsActive: 4,
				},
				recoveredGauges: null,
			}),
		).toContain(
			"overload phase did not recover to its steady-state gauge baseline",
		);
		expect(
			evaluateOverloadEvidence({ ...valid, recoveredGauges: null }),
		).toContain(
			"overload phase recorded no gauge sample that met the steady-state baseline",
		);
		expect(
			evaluateOverloadEvidence({
				...valid,
				limitExceededDelta: 1,
				rateLimitedDelta: 0,
				admissionShedCount: 0,
			}),
		).toContain(
			"overload phase attempted 3 sessions but shed none; quiescence alone is not shed-and-recover evidence",
		);
		expect(
			evaluateOverloadEvidence({
				...valid,
				steadyStateBeforeOverload: {
					...steady,
					queuedBytesGlobal: 4,
				},
				postOverloadGauges: recovered,
			}),
		).toEqual([]);
		expect(
			evaluateOverloadEvidence({
				...valid,
				acceptedSessions: 1,
				rejectedSessions: 2,
			}),
		).toContain("overload phase admitted sessions beyond the configured cap");
		expect(
			evaluateOverloadEvidence({
				...valid,
				rejectedSessions: 0,
				limitExceededDelta: 0,
				admissionShedCount: 0,
				postOverloadGauges: {
					...recovered,
					sessionsActive: 11,
					streamTasksActive: 1,
					queuedBytesGlobal: 4,
				},
				recoveredGauges: null,
			}),
		).toEqual([
			"overload phase did not reject any admission",
			"overload phase produced no limit/rate admission-shed evidence",
			"overload phase attempted 3 sessions but shed none; quiescence alone is not shed-and-recover evidence",
			"overload phase recorded no gauge sample that met the steady-state baseline",
			"overload phase did not recover to its steady-state gauge baseline",
		]);
	});

	test("records the actual purge result in each cycle of both allocator arms", async () => {
		const root = mkdtempSync(join(tmpdir(), "webtransport-cycle-relief-"));
		TEMP_ROOTS.push(root);
		for (const disabled of [false, true]) {
			const artifact = join(root, disabled ? "disabled.json" : "enabled.json");
			const completed = await runCommandWithBoundedOutput(
				[process.execPath, "tools/load/rss-cycle-repeat.ts"],
				{
					env: {
						LOAD_SCALE_ARTIFACT_OUT: artifact,
						WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF: disabled ? "1" : "0",
					},
					outerTimeoutMs: 15_000,
				},
			);
			expect(completed.timedOut).toBe(false);
			const result = JSON.parse(readFileSync(artifact, "utf8")) as {
				warmup: CycleSample;
				cycles: CycleSample[];
				failures: string[];
				ratioCycle3ToCycle1: number | null;
			};
			expect(result.cycles).toHaveLength(3);
			const verdict = evaluateCycleRepeat(result.cycles);
			expect(result.failures).toEqual(verdict.failures);
			expect(result.ratioCycle3ToCycle1).toBe(verdict.ratioCycle3ToCycle1);
			expect(completed.exitCode).toBe(verdict.failures.length ? 1 : 0);
			expect(completed.exitSignal).toBeNull();
			for (const [index, sample] of [
				result.warmup,
				...result.cycles,
			].entries()) {
				expect(sample.cycle).toBe(index);
				expect(sample.sessionsObserved).toBe(1);
				expect(sample.streamsObserved).toBe(1);
				expect(sample.datagramsObserved).toBe(1);
				expect(sample.allocatorRelief?.applied).toBe(!disabled);
				expect(sample.allocatorRelief?.refusedReason).toBe(
					disabled ? "disabled" : null,
				);
			}
		}
	}, 40_000);

	test("fails the 3-cycle repeat when post-close RSS grows across cycles", () => {
		expect(
			evaluateCycleRepeat([
				{ postCloseRssMb: 60 },
				{ postCloseRssMb: 61 },
				{ postCloseRssMb: 62 },
			]),
		).toEqual({
			ratioCycle3ToCycle1: 1.0333,
			failures: [],
		});
		expect(
			evaluateCycleRepeat([
				{ postCloseRssMb: 60 },
				{ postCloseRssMb: 66 },
				{ postCloseRssMb: 70 },
			]),
		).toEqual({
			ratioCycle3ToCycle1: 1.1667,
			failures: [
				"cycle-3 post-close RSS 70.000MB exceeded cycle-1 60.000MB * 1.05 (ratio 1.1667)",
			],
		});
		expect(
			evaluateCycleRepeat([{ postCloseRssMb: 60 }, { postCloseRssMb: 61 }]),
		).toEqual({
			ratioCycle3ToCycle1: null,
			failures: ["cycle repeat recorded 2 cycles; 3 are required"],
		});
	});

	test("rejects unusable cycle data at any position", () => {
		for (const index of [0, 1, 2])
			for (const bad of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
				const cycles = [60, 61, 62].map((n, i) => ({
					postCloseRssMb: i === index ? bad : n,
				}));
				const verdict = evaluateCycleRepeat(cycles);
				expect(
					verdict.failures.length,
					`cycle ${index + 1} value ${bad}`,
				).toBeGreaterThan(0);
				expect(verdict.ratioCycle3ToCycle1).toBeNull();
			}
	});
	test("compares the RSS repeat before rounding its displayed ratio", () => {
		const repeat = (last: number, max = 1.05) =>
			evaluateCycleRepeat(
				[60, 61, last].map((postCloseRssMb) => ({ postCloseRssMb })),
				max,
			);
		expect(repeat(63).failures).toEqual([]);
		expect(repeat(63.001).failures).toHaveLength(1);
		for (const max of [0, -1, Number.NaN, Number.POSITIVE_INFINITY])
			expect(repeat(60, max).failures.length).toBeGreaterThan(0);
	});
	test("scale servers allow ephemeral ports and reject overflowing explicit ranges", () => {
		const errors = (basePort: number) =>
			validateScaleCampaignConfig({
				...validConfig(),
				serverCount: 2,
				basePort,
			}).filter((message) => message.includes("basePort"));
		expect(errors(0)).toEqual([]);
		expect(errors(65534)).toEqual([]);
		for (const invalid of [-1, 1.5, NaN, 65535])
			expect(errors(invalid)).toHaveLength(1);
	});
	test("rejects non-finite scale config values from env-derived input", () => {
		const failures = validateScaleCampaignConfig({
			...validConfig(),
			sessions: Number.NaN,
			maxRecoveryRssRatio: Number.POSITIVE_INFINITY,
		});

		expect(failures).toContain(
			"sessions must be a finite integer greater than 0",
		);
		expect(failures).toContain(
			"maxRecoveryRssRatio must be a finite number greater than 0",
		);
	});

	test("allows datagrams-only and streams-only controls but rejects an empty workload", () => {
		expect(
			validateScaleCampaignConfig({
				...validConfig(),
				streamsPerSec: 0,
			}),
		).toEqual([]);
		expect(
			validateScaleCampaignConfig({
				...validConfig(),
				datagramsPerSec: 0,
			}),
		).toEqual([]);
		const failures = validateScaleCampaignConfig({
			...validConfig(),
			datagramsPerSec: 0,
			streamsPerSec: 0,
		});
		expect(failures).toContain(
			"datagramsPerSec or streamsPerSec must be greater than 0",
		);
	});

	test("H7 binds the source, workload and actual runtime settings", () => {
		const c = {
			...validConfig(),
			sessions: 200,
			durationSec: 180,
			datagramsPerSec: 1000,
			streamsPerSec: 5,
			workloadMode: "single-reader" as const,
		};
		const sha = "a".repeat(40);
		const source = { sha, dirty: false, branch: "test", commandLine: "test" };
		const settings = {
			batchRequested: "64",
			batchSize: 64,
			defaultBatchSize: 64,
			maxBatchSize: 256,
			payloadRequested: null,
			diagnosticsRequested: null,
			diagnosticsEnabled: false,
			payload: "arraybuffer",
		};
		expect(h7Failures(c, source, settings, sha)).toEqual([]);
		expect(h7Failures(c, { ...source, dirty: true }, settings, sha)).toContain(
			"H7 requires a clean expected SHA",
		);
		expect(h7Failures(c, source, settings, "b".repeat(40))).toContain(
			"H7 requires a clean expected SHA",
		);
		expect(h7Failures({ ...c, sessions: 1 }, source, settings, sha)).toContain(
			"invalid H7 workload",
		);
		expect(
			h7Failures(c, source, { ...settings, batchSize: 32 }, sha),
		).toContain("H7 requires default delivery with batch 64");
		expect(
			h7Failures({ ...c, datagramGroup: 12 }, source, settings, sha),
		).toEqual(["H7 refuses grouped datagrams"]);
	});
	test("requires delivery-sensitive drain-all ratios", () => {
		const input = {
			datagramsPerSec: 100,
			streamsPerSec: 0,
			workloadMode: "drain-all" as const,
			minDeliveryRatio: 0.95,
			clientSummaries: [
				{
					...validConfigClientSummary(),
					datagramsSent: 100,
					serverPort: 4433,
				},
			],
			serverDatagramSends: 1,
			serverDatagramsReceived: 90,
			serverDatagramsReceivedByPort: { "4433": 90 },
			serverBidiStreamsOpened: 0,
			serverUniStreamsOpened: 0,
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: null,
		};
		const single = {
			...input,
			workloadMode: "single-reader" as const,
			serverDatagramsReceived: 99,
			serverDatagramsReceivedByPort: { "4433": 99 },
			readerCounts: {
				"4433": {
					expected: 20,
					delivered: 19,
					discarded: 80,
					id: "run:0:1",
					max: 18,
				},
			},
			streamsPerSec: 5,
			serverBidiStreamsOpened: 1,
			serverUniStreamsOpened: 1,
			p99StreamOpenMs: 1,
			clientSummaries: [
				{
					...validConfigClientSummary(),
					datagramsSent: 100,
					serverPort: 4433,
					clientIndex: 0,
					requestedSessions: 5,
					readerFinal: ["reader-final run:0:1 20"],
					loadStreamsOpened: 20,
				},
			],
			serverStreamsAccepted: 19,
			serverStreamsAcceptedByPort: { "4433": 19 },
		};
		expect(evaluateWorkloadEvidence(single)).toEqual([]);
		const seq = new ReaderSequence(20);
		const accept = (s: string) =>
			seq.accept(new TextEncoder().encode(s), "run");
		accept("run:0:1:0");
		accept("run:0:1:8");
		accept("run:0:1:19");
		expect(seq.max, "last valid reader index").toBe(19);
		expect(() => accept("run:0:1:20"), "first invalid reader index").toThrow(
			"invalid or duplicate reader token",
		);
		expect(() => accept("run:1:1:9"), "wrong reader client").toThrow(
			"invalid or duplicate reader token",
		);
		accept("run:0:1:9");
		expect(seq.max, "out of order maximum preserved").toBe(19);
		expect(() => accept("run:0:1:19"), "duplicate final sequence").toThrow(
			"invalid or duplicate reader token",
		);
		expect(
			evaluateWorkloadEvidence({
				...single,
				readerCounts: {
					"4433": {
						...single.readerCounts["4433"],
						delivered: 20,
						max: 19,
						discarded: 79,
					},
				},
				serverDatagramsReceived: 99,
				serverDatagramsReceivedByPort: { "4433": 99 },
				clientSummaries: single.clientSummaries.map((c) => ({
					...c,
					readerFinal: ["reader-final run:0:1 21"],
				})),
			}),
			"sender never exceeds scheduled reader count",
		).toContain("invalid reader send evidence or loss on port 4433");
		expect(() => accept("run:0:1:21")).toThrow(
			"invalid or duplicate reader token",
		);
		for (const v of ["run:0:1:0", "run:0:2:1", "wrong:0:1:2"])
			expect(() => accept(v)).toThrow("invalid or duplicate reader token");
		for (const readerFinal of [
			[],
			["reader-final run:0:1 20", "reader-final run:0:1 20"],
			["reader-final run:0:2 20"],
			["reader-final run:0:1 0"],
			["reader-final run:0:1 NaN"],
			["reader-final run:0:1 21"],
		]) {
			expect(
				evaluateWorkloadEvidence({
					...single,
					clientSummaries: single.clientSummaries.map((s) => ({
						...s,
						readerFinal,
					})),
				}),
			).toContain("invalid reader send evidence or loss on port 4433");
		}
		expect(
			evaluateWorkloadEvidence({
				...single,
				readerCounts: {
					"4433": { ...single.readerCounts["4433"], expected: 40 },
				},
			}),
		).toContain("scheduled workload shortfall on port 4433");
		for (const c of [
			{ expected: 20, delivered: 0, discarded: 100 },
			{ expected: 20, delivered: 19, discarded: 79 },
			{ expected: 20, delivered: NaN, discarded: 81 },
		])
			expect(
				evaluateWorkloadEvidence({ ...single, readerCounts: { "4433": c } }),
			).toContain("invalid single-reader delivery on port 4433");
		expect(
			evaluateWorkloadEvidence({
				...single,
				serverStreamsAccepted: 0,
				serverStreamsAcceptedByPort: { "4433": 0 },
			}),
		).toContain("server stream delivery ratio 0.0000 fell below 0.9500");
		expect(
			evaluateWorkloadEvidence({
				...single,
				serverStreamsAccepted: 21,
				serverStreamsAcceptedByPort: { "4433": 21 },
			}),
		).toContain("invalid stream accounting");
		expect(
			evaluateWorkloadEvidence({
				...input,
				clientSummaries: [
					...input.clientSummaries,
					{
						...validConfigClientSummary(),
						datagramsSent: 100,
						serverPort: 4434,
					},
				],
				serverDatagramsReceived: 194,
				serverDatagramsReceivedByPort: { "4433": 94, "4434": 100 },
			}),
		).toEqual([
			"server datagram delivery ratio for port 4433 0.9400 fell below 0.9500",
		]);
		expect(
			evaluateWorkloadEvidence({ ...single, workloadMode: "unread-pressure" }),
		).toContain("unread-pressure is diagnostic only");
		expect(evaluateWorkloadEvidence(input)).toContain(
			"server datagram delivery ratio 0.9000 fell below 0.9500",
		);
		expect(
			evaluateWorkloadEvidence({
				...input,
				serverDatagramsReceived: 95,
				serverDatagramsReceivedByPort: { "4433": 95 },
			}),
		).toEqual([]);
		expect(
			evaluateWorkloadEvidence({
				...input,
				serverDatagramsReceived: 95,
				serverDatagramsReceivedByPort: { "4433": 94 },
			}),
		).toEqual([
			"invalid datagram accounting",
			"server datagram delivery ratio for port 4433 0.9400 fell below 0.9500",
		]);
		expect(
			evaluateWorkloadEvidence({ ...input, p99HandshakeMs: null }),
		).toContain("missing handshake p99 evidence");
		expect(
			evaluateWorkloadEvidence({ ...input, serverDatagramErrors: 2 }),
		).toContain("server workload observed 2 datagram exercise errors");
		expect(
			evaluateWorkloadEvidence({ ...input, serverStreamErrors: 3 }),
		).toContain("server workload observed 3 stream exercise errors");
	});

	test("A09 setup-only traffic cannot satisfy measured workload evidence", () => {
		const setup = {
			...validConfigClientSummary(),
			datagramsSent: 1,
			streamsOpened: 4,
			loadStreamsOpened: 0,
		};
		const load = {
			...setup,
			serverPort: 4434,
			datagramsSent: 2,
			streamsOpened: 5,
			loadStreamsOpened: 1,
		};
		const check = (
			clientSummaries: Parameters<
				typeof evaluateWorkloadEvidence
			>[0]["clientSummaries"],
		) =>
			evaluateWorkloadEvidence({
				datagramsPerSec: 1,
				streamsPerSec: 1,
				workloadMode: "probe",
				clientSummaries,
				serverDatagramSends: clientSummaries.length,
				serverDatagramsReceived: clientSummaries.reduce(
					(n, c) => n + c.datagramsSent,
					0,
				),
				serverDatagramsReceivedByPort: Object.fromEntries(
					clientSummaries.map((c) => [c.serverPort, c.datagramsSent]),
				),
				serverBidiStreamsOpened: 2,
				serverUniStreamsOpened: 1,
				serverDatagramErrors: 0,
				serverStreamErrors: 0,
				p99HandshakeMs: 1,
				p99DatagramEnqueueMs: 1,
				p99StreamOpenMs: 1,
			});
		expect(check([setup]), "A09 setup credit").toEqual([
			"workload did not send any datagrams despite a positive datagram rate target",
			"workload did not open any streams despite a positive stream rate target",
		]);
		expect(check([load])).toEqual([]);
		expect(
			check([load, { ...setup, loadStreamsOpened: undefined }]),
			"A09 masked port",
		).toEqual([
			"load-client on port 4433 has no measured datagrams after setup",
			"load-client on port 4433 has no measured streams after setup",
		]);
	});

	test("requires p99 evidence only for active traffic lanes", () => {
		const input = {
			datagramsPerSec: 1,
			streamsPerSec: 1,
			clientSummaries: [
				{
					...validConfigClientSummary(),
					datagramsSent: 2,
					streamsOpened: 6,
					loadStreamsOpened: 2,
				},
			],
			serverDatagramSends: 1,
			serverDatagramsReceived: 2,
			serverDatagramsReceivedByPort: { "4433": 2 },
			serverBidiStreamsOpened: 1,
			serverUniStreamsOpened: 1,
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: 1,
		};
		expect(evaluateWorkloadEvidence(input)).toEqual([]);
		for (const [field, name, rate] of [
			["p99HandshakeMs", "handshake", null],
			["p99DatagramEnqueueMs", "datagram enqueue", "datagramsPerSec"],
			["p99StreamOpenMs", "stream open", "streamsPerSec"],
		] as const) {
			expect(evaluateWorkloadEvidence({ ...input, [field]: 0 })).toEqual([]);
			for (const value of [
				null,
				undefined,
				Number.NaN,
				Number.POSITIVE_INFINITY,
				Number.NEGATIVE_INFINITY,
				-1,
			]) {
				const sample = { ...input, [field]: value };
				const problem = value == null ? "missing" : "invalid";
				expect(evaluateWorkloadEvidence(sample), `${field}=${value}`).toEqual([
					`${problem} ${name} p99 evidence`,
				]);
				if (rate)
					expect(
						evaluateWorkloadEvidence({ ...sample, [rate]: 0 }),
						`disabled ${field}=${value}`,
					).toEqual(value == null ? [] : [`invalid ${name} p99 evidence`]);
			}
		}
	});

	test("requires the workload to populate datagram and stream evidence before trusting p99s", () => {
		expect(
			evaluateWorkloadEvidence({
				datagramsPerSec: 10,
				streamsPerSec: 1,
				clientSummaries: [
					{
						clientIndex: 0,
						serverPort: 4433,
						requestedSessions: 1,
						okSessions: 1,
						sessionErrors: 0,
						datagramsSent: 0,
						datagramErrors: 0,
						streamsOpened: 0,
						streamErrors: 0,
						successRate: 1,
						exitCode: 0,
						exitSignal: null,
						timedOut: false,
						forceKilled: false,
						stdoutDrainTimedOut: false,
						stderrDrainTimedOut: false,
						durationMs: 1,
						stderr: "",
					},
				],
				serverDatagramSends: 0,
				serverBidiStreamsOpened: 0,
				serverUniStreamsOpened: 0,
				serverDatagramErrors: 0,
				serverStreamErrors: 0,
				p99HandshakeMs: 1,
				p99DatagramEnqueueMs: 1,
				p99StreamOpenMs: 1,
			}),
		).toEqual([
			"workload did not send any datagrams despite a positive datagram rate target",
			"server workload did not send any datagrams despite a positive datagram rate target",
			"workload did not open any streams despite a positive stream rate target",
			"server workload did not open any bidirectional streams despite a positive stream rate target",
			"server workload did not open any unidirectional streams despite a positive stream rate target",
		]);
	});

	test("A06 and A09 campaign invokes the bounded supervisor and probe handlers", async () => {
		// Complement the behavioral controls. A comment or unused helper cannot
		// satisfy the requirement that the campaign calls the tested functions.
		const ts = await import("typescript");
		const source = ts.createSourceFile(
			"distributed-scale.ts",
			readFileSync(new URL("./distributed-scale.ts", import.meta.url), "utf8"),
			ts.ScriptTarget.Latest,
			true,
		);
		function calls(name: string) {
			const fn = source.statements.find(
				(node) => ts.isFunctionDeclaration(node) && node.name?.text === name,
			);
			if (!fn) throw new Error(`missing ${name}`);
			const names: string[] = [];
			function walk(node: import("typescript").Node) {
				if (ts.isCallExpression(node))
					names.push(node.expression.getText(source).replace(/\s+/g, ""));
				ts.forEachChild(node, walk);
			}
			walk(fn);
			return names;
		}
		expect(calls("runLoadClient")).toContain("runCommandWithBoundedOutput");
		expect(calls("runCommandWithBoundedOutput")).toContain(
			"awaitTerminatedChild",
		);
		const campaign = calls("runOneCampaign");
		expect(
			campaign.filter((name) => name === "closeCampaignServer"),
			"A06 normal and cleanup close",
		).toHaveLength(2);
		expect(campaign).toContain("exerciseServerStreamProbe");
		expect(campaign).toContain("runProbeStreamHandlers");
		expect(
			campaign.filter((name) => name === "echoProbeAndDrain"),
			"A09 probe and drain-all echo",
		).toHaveLength(2);
		expect(campaign).toContain("session.incomingDatagrams");
		expect(campaign).toContain("session.sendDatagram");
	});

	test("A06 supervises a hung process and preserves a normal exit", async () => {
		const reaps: number[] = [];
		const supervisor = (await campaignFixture()).supervisor((exit, grace) => {
			reaps.push(grace);
			return awaitTerminatedChild(exit, grace);
		});
		const run = (source: string) =>
			supervisor([process.execPath, "-e", source], {
				outerTimeoutMs: 1000,
				terminateGraceMs: 300,
				drainTimeoutMs: 500,
			});
		const normal = await run('console.log("finished")');
		expect(normal).toMatchObject({
			timedOut: false,
			exitCode: 0,
			exitSignal: null,
			forceKilled: false,
			stdoutDrainTimedOut: false,
			stderrDrainTimedOut: false,
		});
		expect(normal.stdout.trim()).toBe("finished");
		// Emergency self-exit also makes a removed outer deadline fail by assertion.
		const hung = await run(
			'console.log("started"); setTimeout(()=>process.exit(0),4500)',
		);
		expect(hung.stdout.trim()).toBe("started");
		expect(hung.timedOut, "A06 hung process must time out").toBe(true);
		expect(hung.exitCode).not.toBe(0);
		expect(reaps, "deadline triggers final bounded reap").toEqual([300]);
	}, 10000);

	test("A06 rejects completion after the deadline before the outer watchdog", async () => {
		const late = async () => {
			await Bun.sleep(100);
			return { code: 0, signal: null };
		};
		await expect(
			awaitTerminatedChild(late(), 20),
			"late child exit must reject",
		).rejects.toThrow("child.exited timed out after 20ms");
		await expect(
			closeCampaignServer({ close: late }, 20),
			"late server close must reject",
		).rejects.toThrow("server.close timed out after 20ms");
	});
	test("A06 bounds final child reap and actual server close", async () => {
		const pending = new Promise<never>(() => {});
		const exit = { code: 7, signal: null };
		expect(await awaitTerminatedChild(Promise.resolve(exit), 100)).toEqual(
			exit,
		);
		await expect(
			awaitWithTimeout("test guard", awaitTerminatedChild(pending, 20), 1000),
		).rejects.toThrow("child.exited timed out after 20ms");
		let calls = 0;
		expect(
			await closeCampaignServer(
				{
					close: async () => {
						calls++;
						return 17;
					},
				},
				100,
			),
		).toBe(17);
		await expect(
			awaitWithTimeout(
				"test guard",
				closeCampaignServer(
					{
						close() {
							calls++;
							return pending;
						},
					},
					20,
				),
				1000,
			),
		).rejects.toThrow("server.close timed out after 20ms");
		expect(calls).toBe(2);
		await expect(
			closeCampaignServer(
				{
					close: async () => {
						throw new Error("close failed");
					},
				},
				100,
			),
		).rejects.toThrow("close failed");
	});

	test("A06 attributes a single held pipe after successful parent exit", async () => {
		const fixture = await campaignFixture();
		for (const held of ["stdout", "stderr"] as const) {
			const reaps: number[] = [];
			const child = Object.assign(new EventEmitter(), {
				pid: 12345,
				stdout: new PassThrough(),
				stderr: new PassThrough(),
			});
			const run = fixture.isolatedPipes(
				() => child,
				async (pid) => {
					reaps.push(pid);
					return true;
				},
			);
			const pending = run(["unused"], {
				outerTimeoutMs: 1000,
				drainTimeoutMs: 15,
			});
			try {
				child.stdout.write("out");
				child.stderr.write("err");
				child[held === "stdout" ? "stderr" : "stdout"].end();
				child.emit("exit", 0, null);
				const result = await awaitWithTimeout(
					"bounded held pipe",
					pending,
					2000,
				);
				expect(result.stdoutDrainTimedOut, "only stdout stalled").toBe(
					held === "stdout",
				);
				expect(result.stderrDrainTimedOut, "only stderr stalled").toBe(
					held === "stderr",
				);
				expect(result.timedOut, "EOF deadline outranks exit zero").toBe(true);
				expect(result.forceKilled, "pipe holders required escalation").toBe(
					true,
				);
				expect(reaps, "one holder cleanup").toEqual([12345]);
				expect(result.stdout, "retain partial stdout").toBe("out");
				expect(result.stderr, "retain partial stderr").toBe("err");
			} finally {
				child.stdout.destroy();
				child.stderr.destroy();
			}
		}
	});
	test("terminates descendant-held pipes and records timeout and drain metadata", async () => {
		const tempRoot = mkdtempSync(join(tmpdir(), "wt-distributed-scale-"));
		TEMP_ROOTS.push(tempRoot);
		const fixturePath = join(tempRoot, "held-pipe-fixture.mjs");
		writeFileSync(
			fixturePath,
			`
import { spawn } from "node:child_process";
import { writeSync } from "node:fs";

if (process.argv[2] === "grandchild") {
	process.stdout.write("grandchild stdout\\n");
	process.stderr.write("grandchild stderr\\n");
	setTimeout(() => process.exit(0), 8_000);
} else {
	const grandchild = spawn(process.execPath, [process.argv[1], "grandchild"], {
		detached: false,
		stdio: "inherit",
	});
	grandchild.unref();
	writeSync(1, "sessions ok=0 err=1\\n");
	writeSync(2, "parent exiting\\n");
	await new Promise((resolve) => setTimeout(resolve, 25));
}
`,
			"utf8",
		);

		const result = await runCommandWithBoundedOutput(
			[process.execPath, fixturePath],
			{
				cwd: tempRoot,
				outerTimeoutMs: 2_000,
				terminateGraceMs: 500,
				drainTimeoutMs: 500,
			},
		);

		expect(result.stdout).toContain("sessions ok=0 err=1");
		expect(result.stderr).toContain("parent exiting");
		expect(result.timedOut).toBe(true);
		expect(result.forceKilled).toBe(true);
		expect(result.stdoutDrainTimedOut || result.stderrDrainTimedOut).toBe(true);
	});
});

function validConfig(): ScaleCampaignConfig {
	return {
		label: "scale",
		sessions: 4,
		durationSec: 2,
		serverCount: 1,
		clientCount: 1,
		basePort: 4433,
		datagramsPerSec: 10,
		streamsPerSec: 1,
		workloadMode: "probe",
		minDeliveryRatio: 0.95,
		minSuccessRate: 1,
		maxRssMb: 256,
		maxRecoveryRssRatio: 1.25,
		maxFairnessGap: 0.1,
		maxStreamErrorRate: 0,
		p99HandshakeMs: 100,
		p99DatagramEnqueueMs: 10,
		p99StreamOpenMs: 20,
		minLiveSessions: 1,
		minLiveSetHoldMs: 10,
		minSourceIdentityCount: 1,
		overloadSessionsPerServer: 1,
		overloadRecoveryTimeoutMs: 1000,
		artifactPath: "/tmp/distributed-scale.json",
		clientTargetHost: "127.0.0.1",
		clientLaunches: [
			{
				label: "default",
				commandPrefix: [],
			},
		],
	};
}

function validConfigClientSummary(): {
	clientIndex: number;
	serverPort: number;
	requestedSessions: number;
	okSessions: number;
	sessionErrors: number;
	datagramsSent: number;
	datagramErrors: number;
	streamsOpened: number;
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
} {
	return {
		clientIndex: 0,
		serverPort: 4433,
		requestedSessions: 1,
		okSessions: 1,
		sessionErrors: 0,
		datagramsSent: 0,
		datagramErrors: 0,
		streamsOpened: 0,
		streamErrors: 0,
		successRate: 1,
		exitCode: 0,
		exitSignal: null,
		timedOut: false,
		forceKilled: false,
		stdoutDrainTimedOut: false,
		stderrDrainTimedOut: false,
		durationMs: 1,
		stderr: "",
	};
}

describe("release promotion gating", () => {
	test("isPromotable rejects unresolved review-required diagnostics", () => {
		expect(
			isPromotable({ failures: [], reviewRequired: ["cold-start review"] }),
		).toBe(false);
		expect(isPromotable({ failures: ["boom"], reviewRequired: [] })).toBe(
			false,
		);
		expect(isPromotable({ failures: [], reviewRequired: [] })).toBe(true);
		expect(
			isPromotable({
				scenario: "grouped-datagrams",
				failures: [],
				reviewRequired: [],
			}),
		).toBe(false);
	});

	test("artifact document embeds promotable=false for review-required summaries", () => {
		const summary = {
			failures: [],
			reviewRequired: ["cold-start RSS diagnostic requires review"],
		} as unknown as RunSummary;
		const config = { artifactPath: "/tmp/x.json" } as ScaleCampaignConfig;
		const doc = buildArtifactDocument(config, summary);
		expect(doc.promotable).toBe(false);
		expect(doc.acknowledgedReviewRequired).toBe(false);
	});

	test("LOAD_SCALE_ACK_REVIEW is refused for release-evidence artifact paths", async () => {
		const prev = process.env.LOAD_SCALE_ACK_REVIEW;
		process.env.LOAD_SCALE_ACK_REVIEW = "1";
		try {
			await expect(
				runScaleCampaign({
					artifactPath: ".release-evidence/load/load-scale-artifact.json",
				} as ScaleCampaignConfig),
			).rejects.toThrow(/refused for artifacts under \.release-evidence/);
		} finally {
			if (prev === undefined) delete process.env.LOAD_SCALE_ACK_REVIEW;
			else process.env.LOAD_SCALE_ACK_REVIEW = prev;
		}
	});

	test("aborted campaigns never synthesize passing memory ratios", () => {
		const sample = {
			rssMb: 50,
			heapUsedMb: 1,
			externalMb: 1,
			arrayBuffersMb: 0,
		};
		const memory = buildMemoryTelemetry({
			coldStart: sample,
			serviceReady: sample,
			peak: sample,
			preClose: sample,
			postClose: sample,
			aborted: true,
		});
		expect(memory.coldStartRecoveryRatio).toBeNull();
		expect(memory.serviceReadyRecoveryRatio).toBeNull();
		expect(memory.coldStartDiagnostic.status).toBe("aborted");
	});
});

test("warmup requires the server's own receipt even if the child has exited", async () => {
	const first = warmupReceipt(1000);
	const other = warmupReceipt(10);
	let settled = false;
	const wait = first.wait().then(() => {
		settled = true;
	});
	await Promise.resolve();
	expect(settled).toBe(false);
	first.record();
	await wait;
	expect(settled).toBe(true);
	await expect(other.wait()).rejects.toThrow(
		"RSS warmup server datagram receipt timed out",
	);
	const early = warmupReceipt(1000);
	early.record();
	await expect(early.wait()).resolves.toBeUndefined();
});

test("probe handoff counts the entire first batch once and echoes only the first item", async () => {
	const seen: number[] = [];
	const echoes: number[][] = [];
	const tails: number[] = [];
	const size = __TESTING__.datagramBatchConfigForTests().batchSize;
	const batch = [
		new Uint8Array([9, 2]),
		new Uint8Array([1]),
		new Uint8Array([7]),
	].slice(0, Math.max(1, size));
	const expected = batch.map(() => 1);
	const session = __TESTING__.createNativeServerSessionForTests({
		readDatagram: async () => {
			expect(size).toBe(0);
			return batch[0];
		},
		readDatagramBatch: async (max: number) => {
			expect(max).toBe(size);
			return batch;
		},
		sendDatagram: async (b: Uint8Array) => {
			echoes.push([...b]);
		},
		discardDatagrams: async () => {
			expect(seen).toEqual(expected);
			return 17;
		},
	});
	await echoProbeAndDrain(
		session,
		Date.now() + 1000,
		(n) => seen.push(n),
		(n) => tails.push(n),
	);
	expect(seen).toEqual([...expected, 17]);
	expect(echoes).toEqual([[9, 2]]);
	expect(tails).toEqual([expected.length - 1]);
});
test("EOF before a probe cannot create delivery or echo credit", async () => {
	const session = __TESTING__.createNativeServerSessionForTests({
		readDatagramBatch: async () => null,
		readDatagram: async () => null,
	});
	const seen: number[] = [];
	await echoProbeAndDrain(
		session,
		Date.now() + 1000,
		(n) => seen.push(n),
		(n) => seen.push(n),
	);
	expect(seen).toEqual([]);
});

async function withDatagramGroup<T>(
	value: string | undefined,
	run: () => T | Promise<T>,
): Promise<T> {
	const previous = process.env.LOAD_SCALE_DATAGRAM_GROUP;
	const set = (v: string | undefined) => {
		if (v === undefined) delete process.env.LOAD_SCALE_DATAGRAM_GROUP;
		else process.env.LOAD_SCALE_DATAGRAM_GROUP = v;
	};
	set(value);
	try {
		return await run();
	} finally {
		set(previous);
	}
}

function runScript(
	path: string,
	args: string[],
	env: Record<string, string>,
	cwd = fileURLToPath(new URL("../..", import.meta.url)),
) {
	const inherited = Object.fromEntries(
		Object.entries(process.env).filter(([k]) => !k.startsWith("LOAD_SCALE_")),
	);
	return spawnSync(process.execPath, [path, ...args], {
		cwd,
		env: { ...inherited, ...env },
		encoding: "utf8",
		timeout: 20_000,
	});
}

describe("grouped-datagrams scenario", () => {
	test("the group size is absent at 1 and strict everywhere else", async () => {
		const unset = await withDatagramGroup(undefined, configFromEnv);
		expect(unset).not.toHaveProperty("datagramGroup");
		const one = await withDatagramGroup("1", configFromEnv);
		expect(JSON.stringify(one)).toBe(JSON.stringify(unset));
		for (const n of [2, 12, 64])
			expect(await withDatagramGroup(String(n), configFromEnv)).toEqual({
				...unset,
				datagramGroup: n,
			});
		for (const bad of [
			"",
			"0",
			"65",
			"100",
			"-1",
			"+12",
			"012",
			" 12",
			"12.0",
			"1e1",
			"twelve",
		])
			await expect(
				withDatagramGroup(bad, configFromEnv),
				JSON.stringify(bad),
			).rejects.toThrow("LOAD_SCALE_DATAGRAM_GROUP must be an integer");
	});

	test("only the primary clients receive the group flag", async () => {
		const fixture = await campaignFixture();
		for (const value of [undefined, "1", "12"]) {
			const commands: string[][] = [];
			let live = false;
			let admit: () => void;
			const memory = {
				rssMb: 10,
				heapUsedMb: 1,
				externalMb: 1,
				arrayBuffersMb: 0,
			};
			const run = fixture.launches({
				crypto: { randomUUID: () => "fixture" },
				Bun: {
					sleep: () => new Promise<void>((resolve) => setImmediate(resolve)),
				},
				generateLocalhostCert: () => ({ cleanup() {} }),
				ensureClientBinary: async () => "controlled-client",
				getMemorySample: () => memory,
				sampleComparatorMemory: async () => memory,
				createServer: ({
					onSession,
				}: {
					onSession: (session: unknown) => void;
				}) => {
					admit = () => onSession({ peer: { ip: "192.0.2.77" }, close() {} });
					return {
						address: { port: 4433 },
						metricsSnapshot: () => ({
							...ZERO_GAUGES,
							sessionsActive: live ? 4 : 0,
							streamTasksActive: live ? 20 : 0,
						}),
						close: async () => {},
					};
				},
				checkPrimary: () => {},
				runCommandWithBoundedOutput: async (command: string[]) => {
					commands.push(command);
					const n = command[command.indexOf("--sessions") + 1]!;
					live = n === "4" || live;
					admit();
					return {
						...validConfigClientSummary(),
						stdout: `sessions ok=${n} err=0\ndatagrams sent=1 err=0\nstreams opened=1 err=0\n`,
					};
				},
				drainSessionDatagramsBeforeDeadline: async (
					_: unknown,
					_deadline: number,
					count: (n: number) => void,
				) => count(1),
				drainSessionStreamsBeforeDeadline: async (
					_: unknown,
					_deadline: number,
					count: () => void,
				) => count(),
				echoProbeAndDrain: async () => {},
				runProbeStreamHandlers: async () => {},
				closeCampaignServer: async () => ({}),
			});
			const config = {
				...(await withDatagramGroup(value, configFromEnv)),
				...validConfig(),
				overloadSessionsPerServer: 3,
			};
			await awaitWithTimeout("captured launches", run(config), 5000);
			const { datagramsPerSec, streamsPerSec } = warmupWorkloadPerServer();
			const argv = (
				sessions: number,
				duration: number,
				datagrams: number,
				streams: number,
				sessionErrors: number,
				group: string[],
				tail: string[],
			) => [
				"controlled-client",
				"--url",
				"https://127.0.0.1:4433",
				"--sessions",
				String(sessions),
				"--duration",
				String(duration),
				"--datagrams-per-sec",
				String(datagrams),
				...group,
				"--streams-per-sec",
				String(streams),
				"--max-session-errors",
				String(sessionErrors),
				"--max-datagram-errors",
				"0",
				"--max-stream-errors",
				"0",
				...tail,
			];
			const group = value === "12" ? ["--datagram-group", "12"] : [];
			expect(commands, `warmup, primary, overload at ${value}`).toEqual([
				argv(
					warmupSessionsPerServer(),
					1,
					datagramsPerSec,
					streamsPerSec,
					0,
					[],
					["--skip-probes"],
				),
				argv(4, 2, 10, 1, 0, group, []),
				argv(3, 1, 0, 0, 3, [], ["--skip-probes"]),
			]);
		}
	}, 15000);

	test("a clean grouped run is marked, not promotable and exits 3", async () => {
		const { declaration, moduleText } = await scaleSource();
		const dir = mkdtempSync(join(tmpdir(), "scale-grouped-"));
		TEMP_ROOTS.push(dir);
		const script = join(dir, "campaign.ts");
		const original = declaration("runOneCampaign");
		expect(moduleText).toContain(original);
		writeFileSync(
			script,
			moduleText.replace(
				original,
				() => `async function runOneCampaign() {
					const outcome = JSON.parse(process.env.CONTROLLED_OUTCOME);
					if (outcome.abort) throw new Error(outcome.abort);
					return outcome;
				}`,
			),
		);
		let runs = 0;
		const run = (group: string | null, outcome: object, ack = false) => {
			const out = join(dir, `artifact-${runs++}.json`);
			const child = runScript(script, [], {
				LOAD_SCALE_ARTIFACT_OUT: out,
				CONTROLLED_OUTCOME: JSON.stringify(outcome),
				...(group ? { LOAD_SCALE_DATAGRAM_GROUP: group } : {}),
				...(ack ? { LOAD_SCALE_ACK_REVIEW: "1" } : {}),
			});
			const { createdAt, ...artifact } = JSON.parse(readFileSync(out, "utf8"));
			artifact.config.artifactPath = "";
			return { status: child.status, stderr: child.stderr, artifact };
		};
		const clean = {
			clientSummaries: [validConfigClientSummary()],
			failures: [],
			reviewRequired: [],
		};
		const marker = { scenario: "grouped-datagrams", datagramGroup: 12 };

		const unset = run(null, clean);
		const one = run("1", clean);
		expect(unset.status).toBe(0);
		expect(unset.artifact.promotable).toBe(true);
		expect(unset.artifact.summary).toEqual(clean);
		expect(unset.artifact.config).not.toHaveProperty("datagramGroup");
		expect(one).toEqual(unset);

		for (const ack of [false, true]) {
			const grouped = run("12", clean, ack);
			expect(grouped.status, `ACK=${ack}`).toBe(3);
			expect(grouped.stderr).toContain("diagnostic scenario, not promotable");
			expect(grouped.artifact.promotable).toBe(false);
			expect(grouped.artifact.config.datagramGroup).toBe(12);
			expect(grouped.artifact.summary).toEqual({ ...clean, ...marker });
		}
		const review = { ...clean, reviewRequired: ["cold-start review"] };
		expect(run("12", review, true).status).toBe(3);

		const failed = run("12", { ...clean, failures: ["missed delivery"] });
		expect(failed.status).toBe(1);
		expect(failed.artifact.summary).toMatchObject(marker);
		const aborted = run("12", { abort: "controlled abort" });
		expect(aborted.status).toBe(1);
		expect(aborted.artifact.summary).toMatchObject({
			...marker,
			failures: ["controlled abort", "incomplete primary client statistics"],
		});
	}, 60000);

	test.skipIf(process.platform === "win32")(
		"refused grouped runs start no process and write no artifact",
		() => {
			const root = mkdtempSync(join(tmpdir(), "scale-refused-"));
			TEMP_ROOTS.push(root);
			const evidence = join(root, ".release-evidence");
			const bin = join(root, "bin");
			const log = join(root, "started.log");
			mkdirSync(evidence);
			mkdirSync(bin);
			for (const name of ["git", "rustc", "cargo", "openssl", "client"])
				writeFileSync(
					join(bin, name),
					`#!/bin/sh\necho ${name} >> '${log}'\nexit 1\n`,
					{ mode: 0o755 },
				);
			const script = fileURLToPath(
				new URL("./distributed-scale.ts", import.meta.url),
			);
			const run = (
				env: Record<string, string>,
				out = join(root, "out.json"),
				cwd = root,
			) =>
				runScript(
					script,
					[],
					{
						PATH: bin,
						LOAD_SCALE_CLIENT_BIN: join(bin, "client"),
						LOAD_SCALE_ARTIFACT_OUT: out,
						...env,
					},
					cwd,
				);
			const group = { LOAD_SCALE_DATAGRAM_GROUP: "12" };
			const refusal = "LOAD_SCALE_DATAGRAM_GROUP is refused";
			for (const [name, child, message] of [
				["H7", run({ ...group, LOAD_SCALE_H7_EVIDENCE: "1" }), refusal],
				[
					"residency",
					run({ ...group, LOAD_SCALE_RESIDENCY_AUDIT: "1" }),
					refusal,
				],
				["evidence", run(group, join(evidence, "out.json")), refusal],
				["relative evidence", run(group, "out.json", evidence), refusal],
				[
					"bad value",
					run({ LOAD_SCALE_DATAGRAM_GROUP: "65" }),
					"LOAD_SCALE_DATAGRAM_GROUP must be an integer",
				],
			] as const) {
				expect(child.status, name).toBe(1);
				expect(child.stderr, name).toContain(message);
				expect(existsSync(log), `${name} started a process`).toBe(false);
				expect(existsSync(join(root, "out.json")), name).toBe(false);
				expect(existsSync(join(evidence, "out.json")), name).toBe(false);
			}
			// The same H7 run without a group gets far enough to ask git.
			expect(run({ LOAD_SCALE_H7_EVIDENCE: "1" }).status).toBe(1);
			expect(readFileSync(log, "utf8")).toContain("git");
			expect(existsSync(join(root, "out.json"))).toBe(true);
		},
		60000,
	);

	test("the cold disposition signer refuses either marker", () => {
		const dir = mkdtempSync(join(tmpdir(), "scale-signer-"));
		TEMP_ROOTS.push(dir);
		const script = fileURLToPath(
			new URL("./sign-cold-disposition.ts", import.meta.url),
		);
		const sign = (name: string, config: object, marker: object) => {
			const path = join(dir, `${name}.json`);
			writeFileSync(
				path,
				JSON.stringify({
					promotable: false,
					config,
					summary: {
						...marker,
						failures: [],
						reviewRequired: ["cold-start review"],
						memory: { coldStartDiagnostic: { status: "review-required" } },
					},
				}),
			);
			const child = runScript(
				script,
				[path, "--reviewer", "test", "--reason", "test"],
				{},
			);
			return {
				status: child.status,
				stderr: child.stderr,
				signed: existsSync(`${path}.disposition.json`),
			};
		};
		expect(sign("gate", {}, {})).toMatchObject({ status: 0, signed: true });
		for (const [name, config, marker] of [
			["config", { datagramGroup: 12 }, {}],
			["scenario", {}, { scenario: "grouped-datagrams" }],
			["group", {}, { datagramGroup: 12 }],
		] as const) {
			const refused = sign(name, config, marker);
			expect(refused, name).toMatchObject({ status: 1, signed: false });
			expect(refused.stderr, name).toContain("diagnostic scenario");
		}
	}, 60000);
});

describe("workload drain barrier", () => {
	function settleWorkloadDrains(tasks: Promise<void>[], ms: number) {
		const drains = new WorkloadDrains();
		for (const task of tasks) drains.track(task);
		return drains.sealAndWait(ms);
	}

	test("waits for new work after transient zero and seals exactly once", async () => {
		const drains = new WorkloadDrains();
		drains.track(Promise.resolve());
		await Promise.resolve();
		expect(drains.sealed, "registration still open").toBe(false);
		let finish!: () => void;
		drains.track(
			new Promise<void>((resolve) => {
				finish = resolve;
			}),
		);
		const result = drains.sealAndWait(5000);
		try {
			expect(drains.sealed, "sealed while pending").toBe(true);
			expect(
				() => drains.track(Promise.resolve()),
				"reject late registration",
			).toThrow("registered after seal");
			await expect(drains.sealAndWait(1)).rejects.toThrow("already sealed");
			expect(
				await Promise.race([result, Bun.sleep(1).then(() => "pending")]),
				"wait for final registration",
			).toBe("pending");
		} finally {
			finish();
		}
		expect(await result, "pending drain finished").toBe(true);
	});

	test("registers every reaction at submission and retains no barrier work at scale", async () => {
		const drains = new WorkloadDrains();
		let done = 0;
		for (let i = 0; i < 20000; i++) {
			const task = Promise.resolve().then(() => {
				done++;
			});
			const original = task.then.bind(task);
			let calls = 0;
			task.then = (...args) => {
				calls++;
				return original(...args);
			};
			drains.track(task);
			expect(calls, "register before settlement " + i).toBe(1);
			if (i % 250 === 249) await Promise.resolve();
		}
		await Promise.resolve();
		expect(done).toBe(20000);
		const schedule = spyOn(globalThis, "setTimeout");
		try {
			expect(await drains.sealAndWait(5000)).toBe(true);
			expect(schedule, "no pending drain work").not.toHaveBeenCalled();
		} finally {
			schedule.mockRestore();
		}
	});

	test("returns only completion for empty and fulfilled drains", async () => {
		expect(await settleWorkloadDrains([], 5000)).toBe(true);
		expect(await settleWorkloadDrains([Promise.resolve()], 5000)).toBe(true);
	});

	test("accounts for rejection but waits for the remaining drain and clears the deadline", async () => {
		const schedule = spyOn(globalThis, "setTimeout");
		const clear = spyOn(globalThis, "clearTimeout");
		const errors: unknown[] = [];
		const failure = new Error("failed drain");
		const failed = Promise.reject(failure);
		failed.catch((error) => errors.push(error));
		let finish!: () => void;
		const pending = new Promise<void>((resolve) => {
			finish = resolve;
		});
		try {
			const barrier = settleWorkloadDrains([failed, pending], 5000);
			const timer = schedule.mock.results[0]?.value;
			expect(schedule.mock.calls[0]?.[1]).toBe(5000);
			expect(timer).toBeDefined();
			const state = await Promise.race([
				barrier,
				Bun.sleep(1).then(() => "pending"),
			]);
			expect(state).toBe("pending");
			expect(errors).toEqual([failure]);
			expect(clear).not.toHaveBeenCalledWith(timer);
			finish();
			expect(await barrier).toBe(true);
			expect(clear).toHaveBeenCalledWith(timer);
		} finally {
			finish();
			schedule.mockRestore();
			clear.mockRestore();
		}
	});

	test("returns null on timeout and preserves late rejection accounting", async () => {
		const schedule = spyOn(globalThis, "setTimeout");
		const clear = spyOn(globalThis, "clearTimeout");
		let fail!: (error: Error) => void;
		const pending = new Promise<void>((_, reject) => {
			fail = reject;
		});
		const failure = new Error("late drain");
		const errors: unknown[] = [];
		pending.catch((error) => errors.push(error));
		try {
			const barrier = settleWorkloadDrains([pending], 10);
			const timer = schedule.mock.results[0]?.value;
			expect(timer).toBeDefined();
			expect(schedule.mock.calls[0]?.[1]).toBe(10);
			expect(await barrier).toBeNull();
			expect(clear).toHaveBeenCalledWith(timer);
			expect(errors).toEqual([]);
			fail(failure);
			await Promise.resolve();
			expect(errors).toEqual([failure]);
		} finally {
			fail(failure);
			schedule.mockRestore();
			clear.mockRestore();
		}
	});
});

describe("late workload evidence accounting", () => {
	function frozenWorkloadFixture(): WorkloadEvidenceSnapshot {
		return {
			probeBatchTail: 99,
			serverDatagramSends: 1,
			serverDatagramsReceived: 99,
			readerCounts: {
				"4433": {
					expected: 20,
					delivered: 19,
					discarded: 80,
					id: "run:0:1",
					max: 18,
				},
			},
			serverDatagramsReceivedByPort: { "4433": 99 },
			serverBidiStreamsOpened: 1,
			serverUniStreamsOpened: 1,
			serverStreamsAccepted: 19,
			serverStreamsAcceptedByPort: { "4433": 19 },
			serverDatagramErrors: 311,
			serverStreamErrors: 0,
		};
	}
	function workloadGradeInput(
		snapshot: WorkloadEvidenceSnapshot,
		workloadMode: "single-reader" | "drain-all" = "single-reader",
	) {
		return {
			datagramsPerSec: 100,
			streamsPerSec: 5,
			workloadMode,
			minDeliveryRatio: 0.95,
			clientSummaries: [
				{
					...validConfigClientSummary(),
					datagramsSent: 100,
					serverPort: 4433,
					requestedSessions: 5,
					readerFinal: ["reader-final run:0:1 20"],
					loadStreamsOpened: 20,
				},
			],
			...snapshot,
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: 1,
		};
	}

	test("serialized summary and failure text cite one frozen count", () => {
		const live = frozenWorkloadFixture();
		const frozen = snapshotWorkloadEvidence(live);
		// Post-cutoff drift: a nested reader record moves and a new port key
		// appears. Neither may reach the graded or serialized totals.
		live.readerCounts["4433"]!.delivered += 7;
		live.serverDatagramsReceivedByPort["9"] = 1;
		const failures = evaluateWorkloadEvidence(workloadGradeInput(frozen));
		expect(failures).toEqual([
			"server workload observed 311 datagram exercise errors",
		]);
		const artifact = workloadArtifactFields(frozen, "single-reader");
		expect(artifact.serverDatagramErrors).toBe(311);
		const cited = Number(
			/observed (\d+) datagram exercise errors/.exec(failures[0]!)![1],
		);
		expect(cited, "failure text must cite the serialized count").toBe(
			artifact.serverDatagramErrors,
		);
		expect(artifact.readerCounts!["4433"]!.delivered).toBe(19);
		expect(
			artifact.serverDatagramsReceivedByPort,
			"new ports after the cutoff stay out of the frozen map",
		).not.toHaveProperty("9");
	});

	test("late success after the freeze fails the run and never improves credit", async () => {
		const live = {
			...frozenWorkloadFixture(),
			serverDatagramsReceived: 94,
			serverDatagramsReceivedByPort: { "4433": 94 },
			serverDatagramErrors: 0,
		};
		const frozen = snapshotWorkloadEvidence(live);
		expect(
			evaluateWorkloadEvidence(workloadGradeInput(frozen, "drain-all")),
		).toContain("server datagram delivery ratio 0.9400 fell below 0.9500");
		const late = Bun.sleep(1).then(() => {
			live.serverDatagramsReceived += 5;
			live.serverDatagramsReceivedByPort["4433"] += 5;
		});
		await awaitWithTimeout("late delivery producer", late, 1_000);
		const final = snapshotWorkloadEvidence(live);
		const assessment = lateWorkloadAssessment(frozen, final, 0);
		expect(assessment.report.lateActivity).toBe(true);
		expect(assessment.report.delta.scalars.serverDatagramsReceived).toBe(5);
		expect(assessment.report.delta.receivedByPort).toEqual({ "4433": 5 });
		expect(assessment.failures.join("\n")).toContain(
			"late activity never improves credit",
		);
		// Credit is graded from the frozen copy: the late +5 could have lifted
		// the delivery ratio, but the frozen grading still fails.
		expect(
			evaluateWorkloadEvidence(workloadGradeInput(final, "drain-all")),
		).toEqual([]);
		expect(
			evaluateWorkloadEvidence(workloadGradeInput(frozen, "drain-all")),
		).toContain("server datagram delivery ratio 0.9400 fell below 0.9500");
	});

	test("late errors fail through the final delta while credit stays frozen", async () => {
		const live = frozenWorkloadFixture();
		const frozen = snapshotWorkloadEvidence(live);
		const late = Bun.sleep(1).then(() => {
			live.serverDatagramErrors += 4;
			live.serverStreamErrors += 2;
		});
		await awaitWithTimeout("late error producers", late, 1_000);
		const final = snapshotWorkloadEvidence(live);
		expect(frozen.serverDatagramErrors).toBe(311);
		expect(final.serverDatagramErrors).toBe(315);
		const assessment = lateWorkloadAssessment(frozen, final, 0);
		expect(assessment.report.delta.scalars).toEqual({
			serverDatagramErrors: 4,
			serverStreamErrors: 2,
		});
		expect(assessment.failures).toHaveLength(1);
		expect(assessment.failures[0]).toContain('"serverDatagramErrors":4');
		expect(evaluateWorkloadEvidence(workloadGradeInput(frozen))).toContain(
			"server workload observed 311 datagram exercise errors",
		);
	});

	test("maps and nested reader records created after the cutoff appear as union-key deltas", () => {
		const live = frozenWorkloadFixture();
		const frozen = snapshotWorkloadEvidence(live);
		live.serverDatagramsReceivedByPort["4434"] = 3;
		live.serverStreamsAcceptedByPort["4434"] = 1;
		live.readerCounts["4434"] = {
			expected: 5,
			delivered: 5,
			discarded: 0,
			id: "run:0:2",
			max: 4,
		};
		live.readerCounts["4433"]!.delivered += 1;
		live.readerCounts["4433"]!.discarded -= 1;
		live.readerCounts["4433"]!.max = 19;
		const final = snapshotWorkloadEvidence(live);
		const assessment = lateWorkloadAssessment(frozen, final, 0);
		expect(assessment.report.lateActivity).toBe(true);
		expect(assessment.report.delta.receivedByPort).toEqual({ "4434": 3 });
		expect(assessment.report.delta.acceptedByPort).toEqual({ "4434": 1 });
		expect(assessment.report.delta.readerRecords).toEqual({
			"4433": { delivered: 1, discarded: -1, max: "18->19" },
			"4434": { record: "late" },
		});
		expect(assessment.failures).toHaveLength(1);
		expect(assessment.failures[0]).toContain('"4434"');
	});

	test("a producer that only times out reports no delta and unknown status", async () => {
		const drains = new WorkloadDrains();
		drains.track(new Promise<void>(() => {}));
		const settled = Promise.resolve();
		drains.track(settled);
		await awaitWithTimeout("settled drain bookkeeping", settled, 250);
		expect(await drains.sealAndWait(10)).toBeNull();
		expect(drains.pending).toBe(1);
		const live = frozenWorkloadFixture();
		const frozen = snapshotWorkloadEvidence(live);
		const final = snapshotWorkloadEvidence(live);
		const assessment = lateWorkloadAssessment(frozen, final, drains.pending);
		expect(assessment.report.lateActivity).toBe(false);
		expect(assessment.report.delta).toEqual({
			scalars: {},
			receivedByPort: {},
			acceptedByPort: {},
			readerRecords: {},
		});
		expect(assessment.failures).toEqual([]);
		expect(assessment.report.outstandingProducers).toBe(1);
		expect(assessment.report.producerStatus).toBe("unknown");
	});

	test("clean control: settled producers leave no delta and settled status", async () => {
		const drains = new WorkloadDrains();
		const live = frozenWorkloadFixture();
		let work!: () => void;
		const pending = new Promise<void>((resolve) => {
			work = resolve;
		});
		drains.track(pending);
		pending.then(() => {
			live.serverDatagramsReceived += 1;
			expect(live.serverDatagramsReceivedByPort["4433"]).toBe(99);
			live.serverDatagramsReceivedByPort["4433"] =
				(live.serverDatagramsReceivedByPort["4433"] ?? 0) + 1;
		});
		work();
		await awaitWithTimeout("in-time producer", pending, 250);
		expect(await drains.sealAndWait(100)).toBe(true);
		expect(drains.pending).toBe(0);
		const frozen = snapshotWorkloadEvidence(live);
		const final = snapshotWorkloadEvidence(live);
		const assessment = lateWorkloadAssessment(frozen, final, drains.pending);
		expect(live.serverDatagramsReceived, "in-time work is credited").toBe(100);
		expect(frozen.serverDatagramsReceived).toBe(100);
		expect(assessment.report.lateActivity).toBe(false);
		expect(assessment.failures).toEqual([]);
		expect(assessment.report.producerStatus).toBe("settled");
		expect(assessment.report.outstandingProducers).toBe(0);
	});
});

test("cycle observers require the exact byte and terminal FIN", async () => {
	const input = (...chunks: Uint8Array[]) =>
		new ReadableStream<Uint8Array>({
			start(controller) {
				for (const chunk of chunks) controller.enqueue(chunk);
				controller.close();
			},
		});
	const payload = new Uint8Array([3]);
	expect(() => checkCyclePayload(3, "datagram", payload)).not.toThrow();
	expect(
		() => checkCyclePayload(3, "datagram", new Uint8Array([2])),
		"cycle identifier mismatch",
	).toThrow("cycle 3 invalid datagram payload");
	expect(
		() => checkCyclePayload(3, "datagram", new Uint8Array([3, 0])),
		"cycle datagram extra bytes",
	).toThrow("cycle 3 invalid datagram payload");
	await expect(readCycleStream(3, input(payload))).resolves.toBeUndefined();
	await expect(
		readCycleStream(3, input()),
		"empty stream earns no credit",
	).rejects.toThrow("cycle 3 invalid stream payload");
	await expect(
		readCycleStream(3, input(new Uint8Array([0]))),
		"wrong cycle stream byte",
	).rejects.toThrow("cycle 3 invalid stream payload");
	await expect(
		readCycleStream(3, input(payload, payload)),
		"one cycle payload then FIN",
	).rejects.toThrow("expected FIN after payload");
});

test("cycle observer failures cannot be erased by settlement or timeout", async () => {
	const ok = Promise.resolve();
	await expect(verifyCycleTasks([ok, ok], 500)).resolves.toBeUndefined();
	await expect(
		verifyCycleTasks([ok], 500),
		"missing cycle receiver",
	).rejects.toThrow("expected one stream receiver and one datagram receiver");
	await expect(
		verifyCycleTasks([ok, Promise.reject(Error("reader failed"))], 500),
		"failed cycle receiver",
	).rejects.toThrow("reader failed");
	const pending = Promise.withResolvers<void>();
	try {
		await expect(
			awaitWithTimeout(
				"guard",
				verifyCycleTasks([ok, pending.promise], 10),
				1000,
			),
			"unsettled cycle receiver",
		).rejects.toThrow("cycle receiver tasks timed out");
	} finally {
		pending.resolve();
	}
});

describe("per-port latency evidence", () => {
	const valid = {
		le: [0.000001, 0.01, 0.02, 0.3],
		cumulativeCount: [500, 950, 990, 999],
		count: 1000,
		sumSecs: 10,
	};
	test("upper bounds include sub-ms, exact gates and the last fraction of a percentile", () => {
		expect(latencyEvidence(valid)).toEqual({
			status: "observed",
			count: 1000,
			overflow: 1,
			p50Ms: 0.001,
			p95Ms: 10,
			p99Ms: 20,
			p999Ms: 300,
		});
		const tail = { ...valid, count: 1001 };
		expect(latencyEvidence(tail)).toMatchObject({
			p99Ms: 300,
			p999Ms: null,
			overflow: 2,
		});
		expect(portLatency([1, 2], [valid, tail]).worst).toBe(300);
		const swapped = portLatency([2, 1], [tail, valid]);
		expect(swapped.worst, "worst may be first").toBe(300);
		expect(
			swapped.evidence.map((e) => [e.port, e.p99Ms]),
			"retain latency port identities",
		).toEqual([
			[2, 300],
			[1, 20],
		]);
		expect(
			portLatency([2, 1], [undefined, valid]).worst,
			"first absent port blocks worst",
		).toBeNull();
	});
	test("missing, empty and overflowing ports cannot disappear behind a healthy peer", () => {
		const empty = {
			...valid,
			count: 0,
			sumSecs: 0,
			cumulativeCount: [0, 0, 0, 0],
		};
		for (const [sample, status] of [
			[undefined, "absent"],
			[empty, "empty"],
			[{ ...valid, count: 1100, sumSecs: 40 }, "overflow"],
		] as const) {
			const result = portLatency([1, 2], [valid, sample]);
			expect(result.worst).toBeNull();
			expect(result.evidence[1]).toMatchObject({ port: 2, status });
		}
		expect(() => portLatency([1, 1], [valid, valid])).toThrow("distinct");
		expect(() => portLatency([1, 2], [valid])).toThrow("distinct");
	});
	test("histogram sums must be possible for the observed bins", () => {
		const sample = {
			le: [0.001],
			cumulativeCount: [100],
			count: 100,
			sumSecs: 0.1,
		};
		expect(latencyEvidence(sample).status).toBe("observed");
		expect(
			latencyEvidence({ ...sample, sumSecs: 99 }).status,
			"impossible finite sum",
		).toBe("invalid");
		const overflow = { ...sample, count: 101, sumSecs: 0.001 };
		expect(latencyEvidence(overflow).status, "overflow exceeds last edge").toBe(
			"invalid",
		);
		expect(latencyEvidence({ ...overflow, sumSecs: 0.001000001 }).status).toBe(
			"observed",
		);
		expect(
			latencyEvidence({
				...sample,
				le: [0.001, 0.002],
				cumulativeCount: [0, 100],
			}).status,
		).toBe("invalid");
	});
	test("reject malformed or inconsistent cumulative evidence", () => {
		for (const patch of [
			{ count: NaN },
			{ count: -1 },
			{ sumSecs: Infinity },
			{ cumulativeCount: [1] },
			{ cumulativeCount: [0, 4, 3, 7] },
			{ cumulativeCount: [1, 2, 3, 1001] },
			{ le: [1, 2, 2, 3] },
			{ le: [1, 2, 3, Infinity] },
		]) {
			expect(latencyEvidence({ ...valid, ...patch }).status).toBe("invalid");
		}
	});

	test("reject structural histogram errors independently of sum bounds", () => {
		// 1, 1, 0 and 2 observations in the four bins. A 9 ms total is
		// feasible (0.5 + 1.5 + 3.5 + 3.5), including with the empty bin.
		const sparse = {
			le: [0.001, 0.002, 0.003, 0.004],
			cumulativeCount: [1, 2, 2, 4],
			count: 4,
			sumSecs: 0.009,
		};
		expect(latencyEvidence(sparse).status).toBe("observed");
		const invalid: [string, Partial<typeof sparse>][] = [
			["unknown count", { count: NaN }],
			["negative count", { count: -1 }],
			["infinite sum", { sumSecs: Infinity }],
			["unknown sum", { sumSecs: NaN }],
			["missing count", { cumulativeCount: [1, 2, 2] }],
			["extra count", { cumulativeCount: [1, 2, 2, 4, 4] }],
			["decreasing count", { cumulativeCount: [1, 2, 1, 4] }],
			["fractional count", { cumulativeCount: [1, 1.5, 2, 4] }],
			["duplicate edge", { le: [0.001, 0.002, 0.002, 0.004] }],
			["decreasing edge", { le: [0.001, 0.002, 0.0015, 0.004] }],
			["fractional ns edge", { le: [0.001, 0.002, 0.0030000001, 0.004] }],
			["infinite edge", { le: [0.001, 0.002, 0.003, Infinity] }],
		];
		for (const [label, patch] of invalid) {
			expect(latencyEvidence({ ...sparse, ...patch }).status, label).toBe(
				"invalid",
			);
		}
	});

	test("reject a cumulative count above total independently of sum bounds", () => {
		// With a small fixture, the implied negative overflow also makes the
		// upper sum bound negative. A 20-billion-second finite bucket budget
		// exceeds one u64-nanosecond duration and isolates the count guard.
		const many = {
			le: [10],
			cumulativeCount: [2_000_000_000],
			count: 2_000_000_000,
			sumSecs: 1,
		};
		expect(latencyEvidence(many).status).toBe("observed");
		expect(
			latencyEvidence({ ...many, cumulativeCount: [2_000_000_001] }).status,
			"cumulative count exceeds total",
		).toBe("invalid");
	});
});

test("capture releases the exact deadline on EOF and pipe errors", async () => {
	const schedule = spyOn(globalThis, "setTimeout");
	const clear = spyOn(globalThis, "clearTimeout");
	try {
		for (const event of ["end", "error"] as const) {
			const pipe = new PassThrough();
			const index = schedule.mock.calls.length;
			const result = awaitCaptureWithinTimeout(captureReadable(pipe), 1739);
			const deadline = schedule.mock.results[index]?.value;
			expect(schedule.mock.calls[index]?.[1], "pipe drain deadline").toBe(1739);
			expect(deadline).toBeDefined();
			const releases = () =>
				clear.mock.calls.filter(([id]) => id === deadline).length;
			expect(releases()).toBe(0);
			if (event === "end") {
				pipe.end("ok");
				expect(await result).toEqual({
					text: "ok",
					ended: true,
					timedOut: false,
				});
			} else {
				pipe.emit("error", new Error("broken"));
				await expect(result).rejects.toThrow(
					"client output pipe failed before EOF",
				);
			}
			expect(releases(), `release ${event} drain timer`).toBe(1);
			pipe.destroy();
		}
	} finally {
		clear.mockRestore();
		schedule.mockRestore();
	}
});

test("A06 capture distinguishes a failed pipe from a normal EOF", async () => {
	const { PassThrough } = await import("node:stream");
	const pipe = new PassThrough();
	const ok = awaitCaptureWithinTimeout(captureReadable(pipe), 1000);
	pipe.end("load-client: PASS\n");
	expect(await ok).toEqual({
		ended: true,
		timedOut: false,
		text: "load-client: PASS\n",
	});
	const broken = new PassThrough();
	const bad = awaitCaptureWithinTimeout(captureReadable(broken), 1000);
	broken.write("load-client: PASS\n");
	broken.emit("error", new Error("read fault"));
	await expect(bad, "A06 failed pipe cannot certify output").rejects.toThrow(
		"client output pipe failed before EOF",
	);
	broken.destroy();
});

test("scale missing session report never invents admission refusals", () => {
	const result = {
		exitCode: 101,
		exitSignal: null,
		timedOut: false,
		forceKilled: false,
		stdoutDrainTimedOut: false,
		stderrDrainTimedOut: false,
		stdout: "",
		stderr: "thread panicked",
		durationMs: 1,
	};
	expect(
		parseLoadClientOutput(result, 10, 4433, 32).sessionErrors,
		"missing output is not a refusal",
	).toBe(0);
	expect(
		parseLoadClientOutput(
			{ ...result, stdout: "load-client: sessions ok=0 err=32\n" },
			10,
			4433,
			32,
		).sessionErrors,
	).toBe(32);
	expect(
		parseLoadClientOutput(
			{ ...result, stdout: "load-client: sessions ok=25 err=7\n" },
			10,
			4433,
			32,
		).sessionErrors,
		"reported partial refusal count",
	).toBe(7);
});

test("A06 Windows tree commands have their own deadline", () => {
	expect(windowsTreeSignal(41, "SIGTERM"), "A06 taskkill deadline").toEqual({
		args: ["/pid", "41", "/t"],
		timeout: 2000,
	});
	expect(windowsTreeSignal(41, "SIGKILL")).toEqual({
		args: ["/pid", "41", "/t", "/f"],
		timeout: 2000,
	});
});

test("aborted primary statistics remain unknown even with real server traffic", () => {
	const missing = {
		...validConfigClientSummary(),
		clientIndex: 1,
		serverPort: 4434,
		requestedSessions: 1000,
		successRate: 0,
		evidenceError: "Error: primary process incomplete",
		stdout: "load-client: arrival=uniform tick_hz=64 latency_stamp=false\n",
		stderr:
			"Error: incomplete tasks: overdue=13 panicked=0 cancelled=13 pending=0",
		exitCode: 1,
		okSessions: 0,
		datagramsSent: 0,
		streamsOpened: 0,
		loadStreamsOpened: undefined,
	};
	const valid = {
		...validConfigClientSummary(),
		clientIndex: 0,
		datagramsSent: 2,
		streamsOpened: 6,
		loadStreamsOpened: 2,
	};
	const base = {
		clientSummaries: [valid],
		totalOkSessions: 1,
		globalSuccessRate: 1,
		fairnessGap: 0,
		serverDatagramsReceived: 100,
		failures: [],
		reviewRequired: [],
	} as unknown as RunSummary;
	const expectedBase = structuredClone(base);
	const expectedValid = structuredClone(valid);
	expect(reportedSummary(base), "complete statistics unchanged").toBe(base);
	expect(base, "complete statistics snapshot").toEqual(expectedBase);
	const mixed = {
		...base,
		clientSummaries: [valid, missing],
		trafficAttribution: {
			serverLatencyScope: "campaign-including-setup" as const,
			clientWorkload: [
				{ clientIndex: 0, port: 4433, datagrams: 1, streams: 2 },
				{ clientIndex: 1, port: 4434, datagrams: 0, streams: 0 },
			],
		},
	};
	const report = reportedSummary(mixed);
	const artifact = buildArtifactDocument(validConfig(), mixed);
	expect(artifact.promotable, "incomplete artifact is not promotable").toBe(
		false,
	);
	expect(artifact.summary, "artifact and printed summary agree").toEqual(
		report,
	);
	expect(
		evaluateWorkloadEvidence({
			datagramsPerSec: 200,
			streamsPerSec: 2,
			workloadMode: "probe",
			clientSummaries: [missing],
			serverDatagramSends: 1,
			serverDatagramsReceived: 100,
			serverBidiStreamsOpened: 2,
			serverUniStreamsOpened: 1,
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: 1,
		}),
		"incomplete workload cannot be labeled zero",
	).toEqual(["client traffic unknown: incomplete primary evidence"]);
	expect(report.clientSummaries[0], "valid peer snapshot").toEqual(
		expectedValid,
	);
	expect(
		report.clientSummaries[1],
		"incomplete counters must be unknown",
	).toMatchObject({
		okSessions: null,
		sessionErrors: null,
		datagramsSent: null,
		streamsOpened: null,
		loadStreamsOpened: null,
		datagramErrors: null,
		streamErrors: null,
		successRate: null,
		stdout: missing.stdout,
		stderr: missing.stderr,
		exitCode: 1,
	});
	expect(
		report.trafficAttribution?.clientWorkload,
		"unknown counts cannot prove no sends",
	).toEqual([
		{ clientIndex: 0, port: 4433, datagrams: 1, streams: 2 },
		{ clientIndex: 1, port: 4434, datagrams: null, streams: null },
	]);
	expect(report, "unknown admission and fairness").toMatchObject({
		totalOkSessions: null,
		globalSuccessRate: null,
		fairnessGap: null,
		serverDatagramsReceived: 100,
	});
	expect(isPromotable(report), "missing counters block promotion").toBe(false);
	expect(
		rampWorkloadFailures(validConfig(), missing),
		"no fabricated offer count",
	).toEqual([
		"load-client 1 offered traffic unknown after ramp: incomplete evidence",
	]);
});

describe("bounded native discard evidence", () => {
	test("native bulk deadlines bind receipt, not just timer dispatch", async () => {
		const now = spyOn(Date, "now").mockReturnValue(1000);
		const timer = spyOn(globalThis, "setTimeout");
		try {
			const seen: number[] = [];
			const count = await bulkDiscardCount("datagram", 2000, async (ms) => {
				seen.push(ms);
				now.mockReturnValue(1100);
				return 17;
			});
			expect(seen, "native window cannot extend past deadline").toEqual([1000]);
			expect(
				timer.mock.calls[0]?.[1],
				"remaining watchdog excludes launch delay",
			).toBe(900);
			expect(count, "timely discard credit").toBe(17);
			expect(
				await bulkDiscardCount("datagram", 2000, async () => null),
				"native EOF is valid",
			).toBe(0);
			expect(
				await bulkDiscardCount("datagram", 2000, async () => 0),
				"native zero is valid",
			).toBe(0);
			await expect(
				bulkDiscardCount("datagram", 2000, async () => {
					now.mockReturnValue(2000);
					return 11;
				}),
				"deadline count cannot be credited",
			).rejects.toThrow(
				"datagram discard report reached deadline (uncredited=11)",
			);
			now.mockReturnValue(1500);
			await expect(
				bulkDiscardCount("uni", 2000, async () => {
					now.mockReturnValue(2001);
					return null;
				}),
				"late EOF cannot mask an overdue report",
			).rejects.toThrow(
				"uni discard report reached deadline (uncredited=null)",
			);
			now.mockReturnValue(2000);
			await expect(
				bulkDiscardCount("bidi", 2000, async (ms) => {
					seen.push(ms);
					return 3;
				}),
				"expired work never starts",
			).rejects.toThrow("bidi discard deadline expired before start");
			expect(seen).toEqual([1000]);
		} finally {
			timer.mockRestore();
			now.mockRestore();
		}
	});
	test("bulk discard rejects malformed counts and preserves operation failures", async () => {
		await expect(
			bulkDiscardCount("datagram", Date.now() + 1000, async () => undefined),
			"undefined is not bulk EOF",
		).rejects.toThrow("invalid datagram discard count");
		await expect(
			bulkDiscardCount("bidi", Date.now() + 1000, async () => -1),
			"negative stream discard count",
		).rejects.toThrow("invalid bidi discard count");
		await expect(
			bulkDiscardCount("uni", Date.now() + 1000, async () => 1.5),
			"fractional stream discard count",
		).rejects.toThrow("invalid uni discard count");
		await expect(
			bulkDiscardCount(
				"datagram",
				Date.now() + 1000,
				async () => Number.MAX_SAFE_INTEGER + 1,
			),
			"unsafe datagram discard count",
		).rejects.toThrow("invalid datagram discard count");
		await expect(
			bulkDiscardCount("datagram", Date.now() + 1000, async () => {
				throw Error("native failed");
			}),
			"native discard errors stay failures",
		).rejects.toThrow("native failed");
	});
	test("a stuck native discard fails before a deferred count can change the report", async () => {
		const pending = Promise.withResolvers<number>();
		const seen: number[] = [];
		const now = spyOn(Date, "now").mockReturnValue(1000);
		try {
			const session = __TESTING__.createNativeServerSessionForTests({
				readDatagramBatch: async () => [new Uint8Array([1])],
				readDatagram: async () => new Uint8Array([1]),
				sendDatagram: async () => {},
				discardDatagrams: async () => pending.promise,
			});
			const drain = echoProbeAndDrain(
				session,
				1010,
				(n) => seen.push(n),
				() => {},
			);
			await expect(
				awaitWithTimeout("guard", drain, 1000),
				"discard timeout must fail the gate",
			).rejects.toThrow("datagram discard report timed out after 10ms");
			pending.resolve(7);
			// Let all promise reactions run, including the native adapter's handoff.
			await Bun.sleep(0);
			expect(seen, "late native completion must not credit the report").toEqual(
				[1],
			);
		} finally {
			pending.resolve(7);
			now.mockRestore();
		}
	});
	test("datagram late report cannot hide behind an echoed setup batch", async () => {
		const now = spyOn(Date, "now").mockReturnValue(1000);
		const credit: number[] = [];
		try {
			const session = __TESTING__.createNativeServerSessionForTests({
				readDatagramBatch: async () => [new Uint8Array([1])],
				readDatagram: async () => new Uint8Array([1]),
				sendDatagram: async () => {},
				discardDatagrams: async () => {
					now.mockReturnValue(2001);
					return 7;
				},
			});
			await expect(
				echoProbeAndDrain(
					session,
					2000,
					(n) => credit.push(n),
					() => {},
				),
				"late native count must fail after echo",
			).rejects.toThrow(
				"datagram discard report reached deadline (uncredited=7)",
			);
			expect(credit, "only setup was measured").toEqual([1]);
		} finally {
			now.mockRestore();
		}
	});
	test("stream drains wait for both directions even when one fails", async () => {
		const pending = Promise.withResolvers<number>();
		const seen: string[] = [];
		const session = __TESTING__.createNativeServerSessionForTests({
			discardBidiStreams: async () => {
				seen.push("bidi");
				return -1;
			},
			discardUniStreams: async () => {
				seen.push("uni");
				return pending.promise;
			},
		});
		let credit = 0;
		const drain = drainSessionStreamsBeforeDeadline(
			session,
			Date.now() + 2000,
			() => credit++,
		);
		const result = drain.then(
			() => "success",
			(e) => String(e),
		);
		try {
			expect(
				await Promise.race([result, Bun.sleep(10).then(() => "pending")]),
				"wait for sibling report",
			).toBe("pending");
			expect(seen.toSorted(), "both stream directions exactly once").toEqual([
				"bidi",
				"uni",
			]);
			pending.resolve(3);
			expect(
				await awaitWithTimeout("stream guard", result, 1000),
				"bidi discard error preserved",
			).toContain("invalid bidi discard count");
			expect(credit, "keep valid sibling completions").toBe(3);
		} finally {
			pending.resolve(3);
		}
	});
	test("uni late report fails without discarding timely bidi evidence", async () => {
		const now = spyOn(Date, "now").mockReturnValue(1000);
		const pending = Promise.withResolvers<number>();
		const session = __TESTING__.createNativeServerSessionForTests({
			discardBidiStreams: async () => 2,
			discardUniStreams: async () => pending.promise,
		});
		let credit = 0;
		try {
			const drain = drainSessionStreamsBeforeDeadline(
				session,
				2000,
				() => credit++,
			);
			await Bun.sleep(1);
			now.mockReturnValue(2001);
			pending.resolve(7);
			await expect(drain, "uni late report rejected").rejects.toThrow(
				"uni discard report reached deadline (uncredited=7)",
			);
			expect(credit, "late uni count excluded").toBe(2);
		} finally {
			pending.resolve(7);
			now.mockRestore();
		}
	});
});

test("failed native discard cannot certify an idle RSS warmup", async () => {
	await expect(
		verifyWarmupDrains(ZERO_GAUGES, [Promise.resolve()], Date.now() + 1000),
	).resolves.toBeUndefined();
	await expect(
		verifyWarmupDrains(
			ZERO_GAUGES,
			[Promise.resolve(), Promise.reject(Error("discard task failed"))],
			Date.now() + 1000,
		),
		"warmup must propagate discard failure",
	).rejects.toThrow("discard task failed");
	await expect(
		verifyWarmupDrains(
			{ ...ZERO_GAUGES, streamTasksActive: 1 },
			[Promise.resolve()],
			Date.now() + 1000,
		),
		"warmup cannot retain tasks",
	).rejects.toThrow("RSS warmup did not reach zero gauges");
	await expect(
		verifyWarmupDrains(
			{ ...ZERO_GAUGES, queuedBytesGlobal: 1 },
			[Promise.resolve()],
			Date.now() + 1000,
		),
		"warmup cannot retain bytes",
	).rejects.toThrow("RSS warmup did not reach zero gauges");
	const pending = Promise.withResolvers<void>();
	try {
		await expect(
			awaitWithTimeout(
				"guard",
				verifyWarmupDrains(ZERO_GAUGES, [pending.promise], Date.now() + 10),
				1000,
			),
			"warmup must bound missing reports",
		).rejects.toThrow("RSS warmup discard reports timed out");
	} finally {
		pending.resolve();
	}
});

test("histogram totals must round-trip through native integer nanoseconds", () => {
	const sample = { le: [10], cumulativeCount: [1_000_000], count: 1_000_000 };
	// 450000 observations at 10s plus 7ns and zeros. Multiplication back
	// to nanoseconds rounds to n+0.5 even though this is a real export.
	const exact = 4_500_000_000_000_007n;
	expect(
		latencyEvidence({ ...sample, sumSecs: Number(exact) / 1e9 }).status,
		"accept exported half-step sum",
	).toBe("observed");
	// At this magnitude the f64 nanosecond spacing is two. Adjacent
	// representable inputs straddle a seconds value that cannot be emitted.
	const lower = Number(9_007_200_000_000_012n) / 1e9;
	const upper = Number(9_007_200_000_000_014n) / 1e9;
	const gap = 9_007_200.000000013;
	expect(lower).toBeLessThan(gap);
	expect(upper).toBeGreaterThan(gap);
	expect(latencyEvidence({ ...sample, sumSecs: lower }).status).toBe(
		"observed",
	);
	expect(latencyEvidence({ ...sample, sumSecs: upper }).status).toBe(
		"observed",
	);
	expect(
		latencyEvidence({ ...sample, sumSecs: gap }).status,
		"reject impossible large sum",
	).toBe("invalid");
	expect(
		latencyEvidence({ ...sample, sumSecs: 0.5e-9 }).status,
		"reject half a nanosecond",
	).toBe("invalid");
});

test("mixed probe delivery excludes setup at the aggregate and per-port boundary", () => {
	const check = (a: number, b: number, echoes = 40, total = a + b) =>
		evaluateWorkloadEvidence({
			workloadMode: "probe",
			datagramsPerSec: 1,
			streamsPerSec: 0,
			clientSummaries: [4433, 4434].map((serverPort, clientIndex) => ({
				...validConfigClientSummary(),
				clientIndex,
				serverPort,
				okSessions: 20,
				requestedSessions: 20,
				datagramsSent: 40,
			})),
			serverDatagramSends: echoes,
			serverDatagramsReceived: total,
			serverDatagramsReceivedByPort: { "4433": a, "4434": b },
			serverBidiStreamsOpened: 0,
			serverUniStreamsOpened: 0,
			serverDatagramErrors: 0,
			serverStreamErrors: 0,
			p99HandshakeMs: 1,
			p99DatagramEnqueueMs: 1,
			p99StreamOpenMs: null,
		});
	expect(check(39, 39), "exact 95 percent after setup").toEqual([]);
	expect(check(38, 40), "one port masked by setup").toEqual([
		"server datagram delivery ratio for port 4433 0.9000 fell below 0.9500",
	]);
	expect(check(38, 39), "aggregate masked by setup").toContain(
		"server datagram delivery ratio 0.9250 fell below 0.9500",
	);
	expect(check(39, 39, 39), "every probe echoed").toContain(
		"probe echo count disagrees with accepted sessions",
	);
	expect(check(39, 39, 40, 79), "probe counters reconcile").toContain(
		"invalid datagram accounting",
	);
	expect(check(19, 40), "setup receipts cannot be negative").toContain(
		"missing setup receipts on port 4433",
	);
});
