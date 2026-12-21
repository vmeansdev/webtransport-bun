import { cleanupBench, runBenchPair } from "./bench-lifecycle.ts";
import { readLoadTranscript } from "./client-transcript.ts";

type Client = Pick<
	Bun.Subprocess,
	"exited" | "kill" | "exitCode" | "signalCode"
>;
export async function buildBandwidthClient(
	root: string,
	spawn: (root: string) => Client = (cwd) =>
		Bun.spawn(
			[
				"cargo",
				"build",
				"-p",
				"reference",
				"--bin",
				"load-client",
				"--release",
			],
			{
				cwd,
				env: { ...process.env, CARGO_TARGET_DIR: cwd + "/target" },
				stdout: "inherit",
				stderr: "inherit",
			},
		),
) {
	await runBenchPair(spawn(root), async () => {}, 1800000, "bandwidth build");
}

export async function collectBandwidth(
	child: Client & {
		stdout: ReadableStream<Uint8Array>;
		stderr: ReadableStream<Uint8Array>;
	},
	deadline: number,
	interval: number,
	sample: () => void,
) {
	const pipes = [child.stdout.getReader(), child.stderr.getReader()] as const;
	let diagnostic = "";
	const read = async (reader: (typeof pipes)[number]) => {
		const decoder = new TextDecoder();
		let text = "";
		for (;;) {
			const { done, value } = await reader.read();
			if (done) return text + decoder.decode();
			text += decoder.decode(value, { stream: true });
			if (reader === pipes[1]) diagnostic = text.slice(-2000);
		}
	};
	let stopped = false;
	let timer: ReturnType<typeof setTimeout> | undefined;
	const polls = async () => {
		let done = false;
		const exited = child.exited.then(() => {
			done = true;
		});
		while (!done && !stopped) {
			await Promise.race([
				exited,
				new Promise<void>((resolve) => {
					timer = setTimeout(resolve, interval);
				}),
			]);
			if (!stopped) sample();
		}
	};
	try {
		return await runBenchPair(
			child,
			async () => {
				const [stdout, stderr] = await Promise.all([
					read(pipes[0]),
					read(pipes[1]),
					polls(),
				]);
				return { stdout, stderr };
			},
			deadline,
			"bandwidth step",
		);
	} catch (error) {
		if (diagnostic) console.error(diagnostic);
		throw error;
	} finally {
		stopped = true;
		clearTimeout(timer);
		await cleanupBench(
			pipes.map((reader) => async () => {
				try {
					await reader.cancel();
				} finally {
					reader.releaseLock();
				}
			}),
		);
	}
}

export function bandwidthResult(
	stdout: string,
	url: string,
	sessions: number,
	duration: number,
	dg: number,
	payload: number,
) {
	if (!Number.isSafeInteger(payload) || payload <= 0)
		throw Error("invalid bandwidth payload");
	const t = readLoadTranscript(
		stdout,
		{
			url,
			sessions,
			duration,
			dg,
			st: 0,
			maxErr: sessions,
			maxStreamErrors: 1000000000,
			skipProbes: true,
		},
		false,
		{ payload, maxDatagramErrors: 1000000000 },
	);
	if (
		t.load ||
		t.opened ||
		t.errors ||
		t.received > t.sent ||
		t.rx !== t.received * payload
	)
		throw Error("inconsistent bandwidth evidence");
	return {
		clientSent: t.sent,
		clientErr: t.dgErr,
		clientReceived: t.received,
		clientBytesTx: t.tx,
		clientBytesRx: t.rx,
		sessionsOk: t.ok,
		sessionsErr: t.err,
	};
}

// H7's receive-only and echo ladders are different measurements. Keep the
// historical echo default only for a caller who leaves the knob unset.
export function bandwidthReceiver(requested: string | undefined) {
	if (requested !== undefined && requested !== "0" && requested !== "1")
		throw Error("BENCH_ECHO must be 0 or 1");
	const echo = requested !== "0";
	const counters = { serverRx: 0, serverRxBytes: 0, echoSent: 0, echoErr: 0 };
	const active = new Set<Promise<void>>();
	let failure: Error | undefined;
	async function consume(session: {
		incomingDatagrams(): AsyncIterable<Uint8Array>;
		sendDatagram(value: Uint8Array): Promise<void>;
	}) {
		for await (const packet of session.incomingDatagrams()) {
			counters.serverRx++;
			counters.serverRxBytes += packet.byteLength;
			if (!echo) continue;
			try {
				await session.sendDatagram(packet);
				counters.echoSent++;
			} catch {
				counters.echoErr++;
			}
		}
	}
	return {
		echo,
		counters,
		onSession(session: Parameters<typeof consume>[0]) {
			const task = consume(session)
				.catch((error) => {
					failure ??= new Error("bandwidth receiver failed", { cause: error });
				})
				.finally(() => active.delete(task));
			active.add(task);
		},
		verify(clientReceived: number) {
			if (failure) throw failure;
			if (
				!echo &&
				(clientReceived !== 0 ||
					counters.echoSent !== 0 ||
					counters.echoErr !== 0)
			)
				throw Error("unexpected echo in receive-only ladder");
		},
		async finish() {
			await Promise.all(active);
			if (failure) throw failure;
		},
	};
}

export function bandwidthInteger(token: string) {
	const value = Number(token);
	if (!/^\d+$/.test(token.trim()) || !Number.isSafeInteger(value) || value <= 0)
		throw Error("invalid bandwidth integer");
	return value;
}

export function bandwidthRates(input: string) {
	return input.split(",").map(bandwidthInteger);
}
