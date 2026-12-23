// Boundary observations support phase attribution and peak checks. Only the
// periodic series is suitable for the time-weighted trend and density rules.
export type Observation = "periodic" | "boundary" | "recovery" | "drain";

export async function observeCampaign<T>(
	intervalMs: number,
	deadlineMs: number,
	observe: (kind: Observation) => Promise<void>,
	campaign: (capture: (kind: Observation) => Promise<void>) => Promise<T>,
	abort: (reason: string) => never,
): Promise<T> {
	let pending = Promise.resolve();
	let stopped = false;
	const capture = (kind: Observation) => {
		if (stopped) return Promise.reject(new Error("sampler stopped"));
		pending = pending.then(() => observe(kind));
		return pending;
	};
	const deadline = setTimeout(
		() => abort("campaign deadline exceeded"),
		deadlineMs,
	);
	let timer: ReturnType<typeof setInterval> | undefined;
	try {
		await capture("periodic");
		timer = setInterval(() => {
			void capture("periodic").catch((error) => abort(String(error)));
		}, intervalMs);
		return await campaign(capture);
	} finally {
		stopped = true;
		clearInterval(timer);
		try {
			await pending;
		} finally {
			clearTimeout(deadline);
		}
	}
}
