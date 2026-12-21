type Sender = Pick<
	Bun.Subprocess,
	"exited" | "kill" | "exitCode" | "signalCode"
>;

export async function boundedBench<T>(
	task: Promise<T>,
	ms: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			task,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => reject(Error(label + " timed out")), ms);
			}),
		]);
	} finally {
		clearTimeout(timer);
	}
}

// Neither a successful producer nor a completed consumer can certify the other.
// The deadline covers readiness, sender exit and the worker report together.
export async function runBenchPair<T>(
	sender: Sender,
	consume: (signal: AbortSignal) => Promise<T>,
	ms: number,
	label: string,
	reapMs = 5000,
): Promise<T> {
	const control = new AbortController();
	const exit = sender.exited.then((code) => {
		if (code !== 0 || sender.signalCode !== null)
			throw Error(
				label + " sender exited " + code + " (" + sender.signalCode + ")",
			);
	});
	try {
		const [, result] = await boundedBench(
			Promise.all([
				exit,
				Promise.resolve().then(() => consume(control.signal)),
			]),
			ms,
			label,
		);
		return result;
	} finally {
		control.abort();
		if (sender.exitCode === null && sender.signalCode === null) {
			sender.kill(process.platform === "win32" ? undefined : "SIGKILL");
			await boundedBench(sender.exited, reapMs, label + " sender reap");
		}
	}
}

export function sinkSamples(values: number[]) {
	if (
		!Array.isArray(values) ||
		values.length === 0 ||
		values.some((v) => !Number.isFinite(v) || v < 0)
	)
		throw Error("missing or invalid sink latencies");
	return values.sort((a, b) => a - b);
}

export function receiveSink(
	worker: Pick<
		Worker,
		"onmessage" | "onerror" | "onmessageerror" | "postMessage"
	>,
	message: unknown,
): Promise<number[]> {
	return new Promise((resolve, reject) => {
		worker.onerror = () => reject(Error("sink worker failed"));
		worker.onmessageerror = () => reject(Error("sink worker message failure"));
		worker.onmessage = ({ data }) => {
			if (data?.active !== 0 || !Array.isArray(data.latencies))
				reject(Error("incomplete sink worker report"));
			else resolve(data.latencies);
		};
		worker.postMessage(message);
	});
}

// Attempt every close even after an earlier failure. No successful row before
// cleanup, including confirmation of the native server close.
export async function cleanupBench(actions: (() => unknown)[], ms = 10000) {
	const results = await boundedBench(
		Promise.allSettled(actions.map((action) => Promise.resolve().then(action))),
		ms,
		"benchmark cleanup",
	);
	for (const result of results)
		if (result.status === "rejected") throw result.reason;
}

export async function sinkParticipants(
	sender: Sender,
	ready: Promise<void>,
	failure: Promise<never>,
	start: () => Promise<number[]>,
	ms: number,
) {
	return runBenchPair(
		sender,
		(signal) =>
			Promise.race([
				failure,
				ready.then(() => {
					if (signal.aborted) throw Error("late sink readiness");
					return start();
				}),
			]),
		ms,
		"sink benchmark",
	);
}
