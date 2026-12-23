// Keep the raw rollup in KiB. RSS is still fully charged apart from LazyFree.
// Clean pages are a proxy for reclaimable file backing, not a deduction.
export type LinuxRollup = {
	atMs: number;
	rss: number;
	lazyFree: number;
	anonymous: number;
	sharedClean: number;
	privateClean: number;
};

export function parseRollup(
	text: string,
	atMs: number,
): LinuxRollup | undefined {
	const lines = text.split("\n");
	const field = (name: string) => {
		const entries = lines.filter((line) => line.startsWith(name + ":"));
		if (entries.length !== 1) return NaN;
		const hit = /^[ \t]+(\d+) kB$/.exec(
			entries[0]?.slice(name.length + 1) ?? "",
		);
		return hit ? Number(hit[1]) : NaN;
	};
	const raw = {
		atMs,
		rss: field("Rss"),
		lazyFree: field("LazyFree"),
		anonymous: field("Anonymous"),
		sharedClean: field("Shared_Clean"),
		privateClean: field("Private_Clean"),
	};
	return partition(raw) ? raw : undefined;
}

export function partition(raw?: LinuxRollup) {
	if (!raw) return null;
	const { atMs, rss, lazyFree, anonymous, sharedClean, privateClean } = raw;
	if (
		![atMs, rss, lazyFree, anonymous, sharedClean, privateClean].every(
			(x) => Number.isSafeInteger(x) && x >= 0,
		) ||
		!atMs ||
		!rss ||
		lazyFree > anonymous ||
		anonymous > rss ||
		sharedClean + privateClean > rss
	)
		return null;
	const clean = Math.min(sharedClean + privateClean, rss - anonymous);
	const charged = rss - lazyFree;
	return {
		clean,
		residual: charged - clean,
		charged,
		chargedAnonymous: anonymous - lazyFree,
	};
}

export function residencyGrowth(cold?: LinuxRollup, post?: LinuxRollup) {
	const start = partition(cold);
	const end = partition(post);
	if (!cold || !post || !start || !end || post.atMs <= cold.atMs) return null;
	const clean = Math.max(0, end.clean - start.clean);
	const residual = Math.max(0, end.residual - start.residual);
	return {
		clean,
		residual,
		total: clean + residual,
		anonymous: end.chargedAnonymous - start.chargedAnonymous,
	};
}
