#!/usr/bin/env bun

/**
 * Masking guard for the allocator-relief work: create, exercise and fully close
 * a native server three times in ONE process and compare post-close RSS across
 * cycles. Relief that only flattens a single close while residency still grows
 * cycle over cycle is masking, not recovery.
 *
 * The workload is deliberately tiny and in-process (one client session, one
 * bidi stream, one datagram) so this driver needs no external load client.
 */

import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import {
	connect,
	createServer,
	releaseNativeMemory,
	type ServerSession,
} from "../../packages/webtransport/src/index.ts";
import { generateLocalhostCert } from "../../packages/webtransport/test/helpers/certs.ts";
import type { AllocatorReliefTelemetry } from "./distributed-scale.ts";

/**
 * One uncounted warmup cycle precedes the three measured cycles: the first
 * full create/load/close pass amortizes runtime lazy initialization (JIT
 * tiers, allocator arenas — ~6 MB on Linux, ~1 MB on macOS), which is
 * one-time cost, not per-cycle growth. The guard's purpose is detecting
 * growth that purging would otherwise mask, so it judges steady-state cycles
 * — the same principle as the harness's service-ready warmup.
 */
const WARMUP_CYCLES = 1;
const CYCLES = 3;
const MAX_CYCLE_RATIO = 1.05;
const CLOSE_TIMEOUT_MS = 10_000;
const DEFAULT_ARTIFACT_PATH = resolve(
	"/private/tmp",
	"webtransport-rss-cycle-repeat.json",
);

export type CycleSample = {
	cycle: number;
	postCloseRssMb: number;
	sessionsObserved: number;
	streamsObserved: number;
	datagramsObserved: number;
	allocatorRelief: AllocatorReliefTelemetry;
};

export function evaluateCycleRepeat(
	cycles: { postCloseRssMb: number }[],
	maxRatio = MAX_CYCLE_RATIO,
): { ratioCycle3ToCycle1: number | null; failures: string[] } {
	if (cycles.length !== CYCLES) {
		return {
			ratioCycle3ToCycle1: null,
			failures: [
				`cycle repeat recorded ${cycles.length} cycles; ${CYCLES} are required`,
			],
		};
	}
	const first = cycles[0] as { postCloseRssMb: number };
	const last = cycles[CYCLES - 1] as { postCloseRssMb: number };
	if (!Number.isFinite(maxRatio) || maxRatio <= 0)
		return {
			ratioCycle3ToCycle1: null,
			failures: ["invalid maximum RSS ratio"],
		};
	for (const [index, sample] of cycles.entries()) {
		if (!Number.isFinite(sample.postCloseRssMb) || sample.postCloseRssMb <= 0)
			return {
				ratioCycle3ToCycle1: null,
				failures: [
					`cycle-${index + 1} post-close RSS was not a positive sample`,
				],
			};
	}
	const rawRatio = last.postCloseRssMb / first.postCloseRssMb;
	const ratio = Number(rawRatio.toFixed(4));
	return {
		ratioCycle3ToCycle1: ratio,
		failures:
			rawRatio > maxRatio
				? [
						`cycle-3 post-close RSS ${last.postCloseRssMb.toFixed(3)}MB exceeded cycle-1 ${first.postCloseRssMb.toFixed(3)}MB * ${maxRatio} (ratio ${ratio})`,
					]
				: [],
	};
}

function rssMb(): number {
	return Number((process.memoryUsage().rss / (1024 * 1024)).toFixed(3));
}

async function settleAndSampleRss(): Promise<number> {
	if (typeof Bun.gc === "function") {
		for (let pass = 0; pass < 3; pass += 1) {
			Bun.gc(true);
			await Bun.sleep(100);
		}
	}
	await Bun.sleep(250);
	return rssMb();
}

async function cycleBound<T>(
	promise: Promise<T>,
	limitMs: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<never>((_, reject) => {
				timer = setTimeout(
					() => reject(new Error(label + " timed out")),
					limitMs,
				);
			}),
		]);
	} finally {
		if (timer !== undefined) clearTimeout(timer);
	}
}

export function checkCyclePayload(
	cycle: number,
	kind: "datagram" | "stream",
	payload: Uint8Array | undefined,
) {
	if (payload?.byteLength !== 1 || payload[0] !== cycle)
		throw Error("cycle " + cycle + " invalid " + kind + " payload");
}

export async function readCycleStream(
	cycle: number,
	readable: ReadableStream<Uint8Array>,
) {
	const reader = readable.getReader();
	try {
		checkCyclePayload(cycle, "stream", (await reader.read()).value);
		if (!(await reader.read()).done)
			throw Error("cycle " + cycle + " expected FIN after payload");
	} finally {
		reader.releaseLock();
	}
}

export async function verifyCycleTasks(
	tasks: readonly Promise<void>[],
	timeoutMs: number,
) {
	const results = await cycleBound(
		Promise.allSettled(tasks),
		timeoutMs,
		"cycle receiver tasks",
	);
	for (const result of results)
		if (result.status === "rejected") throw result.reason;
	if (results.length !== 2)
		throw Error("expected one stream receiver and one datagram receiver");
}

async function runCycle(
	cycle: number,
	cert: { certPem: string; keyPem: string },
): Promise<CycleSample> {
	let sessionsObserved = 0;
	let streamsObserved = 0;
	let datagramsObserved = 0;
	const serverTasks: Promise<void>[] = [];
	const observe = (task: Promise<void>) => {
		serverTasks.push(task);
		// Attach immediately while the client is running. verifyCycleTasks
		// later inspects this same promise, including any rejection.
		void task.catch(() => undefined);
	};

	const server = createServer({
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (session: ServerSession) => {
			sessionsObserved += 1;
			observe(
				(async () => {
					const streams = session.incomingBidirectionalStreams.getReader();
					try {
						const { value } = await streams.read();
						if (!value) throw Error("cycle " + cycle + " missing stream");
						await readCycleStream(cycle, value.readable);
						streamsObserved += 1;
					} finally {
						streams.releaseLock();
					}
				})(),
			);
			observe(
				(async () => {
					for await (const datagram of session.incomingDatagrams()) {
						checkCyclePayload(cycle, "datagram", datagram);
						datagramsObserved += 1;
						break;
					}
				})(),
			);
		},
	});

	try {
		const client = await connect("https://127.0.0.1:" + server.address.port, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const stream = await cycleBound(
				client.createBidirectionalStream(),
				CLOSE_TIMEOUT_MS,
				"cycle stream open",
			);
			stream.write(new Uint8Array([cycle]));
			stream.end();
			await cycleBound(
				client.sendDatagram(new Uint8Array([cycle])),
				CLOSE_TIMEOUT_MS,
				"cycle datagram",
			);
			await Bun.sleep(250);
		} finally {
			client.close();
		}
		await verifyCycleTasks(serverTasks, 2000);
		await cycleBound(client.closed, CLOSE_TIMEOUT_MS, "cycle client.closed");
	} finally {
		await cycleBound(
			server.close(),
			CLOSE_TIMEOUT_MS,
			"cycle " + cycle + " server.close",
		);
	}
	serverTasks.length = 0;
	const applied = releaseNativeMemory();
	const disabled = process.env.WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF === "1";

	return {
		cycle,
		postCloseRssMb: await settleAndSampleRss(),
		sessionsObserved,
		streamsObserved,
		datagramsObserved,
		allocatorRelief: {
			scope: cycle === 0 ? "warmup" : "campaign",
			platform: process.platform,
			applied,
			reportedBytesReleased: null,
			refusedReason: applied ? null : disabled ? "disabled" : "not-applied",
		},
	};
}

export async function runCycleRepeat(): Promise<{
	warmup: CycleSample | null;
	cycles: CycleSample[];
	ratioCycle3ToCycle1: number | null;
	failures: string[];
}> {
	const cert = generateLocalhostCert();
	if (!cert) {
		throw new Error("rss-cycle-repeat: failed to generate localhost TLS cert");
	}
	const cycles: CycleSample[] = [];
	let warmup: CycleSample | null = null;
	try {
		for (let i = 1; i <= WARMUP_CYCLES; i += 1) {
			warmup = await runCycle(0, cert);
		}
		for (let cycle = 1; cycle <= CYCLES; cycle += 1) {
			cycles.push(await runCycle(cycle, cert));
		}
	} finally {
		cert.cleanup();
	}
	const warmupFailures = !warmup
		? ["missing warmup cycle"]
		: warmup.sessionsObserved !== 1 ||
				warmup.streamsObserved !== 1 ||
				warmup.datagramsObserved !== 1
			? [
					`warmup cycle did not exercise the stack: sessions=${warmup.sessionsObserved} streams=${warmup.streamsObserved} datagrams=${warmup.datagramsObserved}`,
				]
			: [];
	const workloadFailures = cycles
		.filter(
			(sample) =>
				sample.sessionsObserved !== 1 ||
				sample.streamsObserved !== 1 ||
				sample.datagramsObserved !== 1,
		)
		.map(
			(sample) =>
				`cycle ${sample.cycle} did not exercise the stack: sessions=${sample.sessionsObserved} streams=${sample.streamsObserved} datagrams=${sample.datagramsObserved}`,
		);
	const expectedRelief =
		process.env.WEBTRANSPORT_DISABLE_ALLOCATOR_RELIEF !== "1";
	const reliefFailures: string[] = [];
	for (const sample of [warmup, ...cycles]) {
		if (sample && sample.allocatorRelief.applied !== expectedRelief) {
			reliefFailures.push(
				`cycle ${sample.cycle} allocator relief applied=${sample.allocatorRelief.applied}, expected ${expectedRelief}`,
			);
		}
	}
	const verdict = evaluateCycleRepeat(cycles);
	return {
		warmup,
		cycles,
		ratioCycle3ToCycle1: verdict.ratioCycle3ToCycle1,
		failures: [
			...warmupFailures,
			...workloadFailures,
			...reliefFailures,
			...verdict.failures,
		],
	};
}

if (import.meta.main) {
	const artifactPath =
		process.env.LOAD_SCALE_ARTIFACT_OUT?.trim() || DEFAULT_ARTIFACT_PATH;
	const result = await runCycleRepeat();
	mkdirSync(dirname(artifactPath), { recursive: true });
	writeFileSync(
		artifactPath,
		JSON.stringify(
			{
				createdAt: new Date().toISOString(),
				bunVersion: Bun.version,
				maxCycleRatio: MAX_CYCLE_RATIO,
				...result,
			},
			null,
			2,
		),
	);
	for (const failure of result.failures) {
		console.error(`rss-cycle-repeat: ${failure}`);
	}
	console.log(`rss-cycle-repeat artifact: ${artifactPath}`);
	process.exit(result.failures.length === 0 ? 0 : 1);
}
