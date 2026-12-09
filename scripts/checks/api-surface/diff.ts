/** Minimal unified diff (3 lines of context) of two texts, `""` when equal. */
export function unifiedDiff(
	expected: string,
	actual: string,
	label: string,
): string {
	if (expected === actual) return "";
	const a = expected.replace(/\n$/, "").split("\n");
	const b = actual.replace(/\n$/, "").split("\n");
	const lcs: Uint32Array[] = Array.from(
		{ length: a.length + 1 },
		() => new Uint32Array(b.length + 1),
	);
	for (let i = a.length - 1; i >= 0; i--)
		for (let j = b.length - 1; j >= 0; j--)
			(lcs[i] as Uint32Array)[j] =
				a[i] === b[j]
					? ((lcs[i + 1] as Uint32Array)[j + 1] as number) + 1
					: Math.max(
							(lcs[i + 1] as Uint32Array)[j] as number,
							(lcs[i] as Uint32Array)[j + 1] as number,
						);
	type Op = { kind: " " | "-" | "+"; text: string; ai: number; bi: number };
	const ops: Op[] = [];
	let i = 0;
	let j = 0;
	while (i < a.length || j < b.length) {
		if (i < a.length && j < b.length && a[i] === b[j]) {
			ops.push({ kind: " ", text: a[i] as string, ai: i++, bi: j++ });
		} else if (
			j < b.length &&
			(i >= a.length ||
				((lcs[i] as Uint32Array)[j + 1] as number) >
					((lcs[i + 1] as Uint32Array)[j] as number))
		) {
			ops.push({ kind: "+", text: b[j] as string, ai: i, bi: j++ });
		} else {
			ops.push({ kind: "-", text: a[i] as string, ai: i++, bi: j });
		}
	}
	const context = 3;
	const changed = ops.flatMap((op, index) => (op.kind === " " ? [] : [index]));
	const lines = [`--- docs/api-surface/${label}`, `+++ ${label} (current)`];
	let c = 0;
	while (c < changed.length) {
		let last = c;
		while (
			last + 1 < changed.length &&
			(changed[last + 1] as number) - (changed[last] as number) <=
				2 * context + 1
		)
			last++;
		const hunk = ops.slice(
			Math.max(0, (changed[c] as number) - context),
			Math.min(ops.length, (changed[last] as number) + context + 1),
		);
		const first = hunk[0] as Op;
		const aLen = hunk.filter((op) => op.kind !== "+").length;
		const bLen = hunk.filter((op) => op.kind !== "-").length;
		lines.push(
			`@@ -${first.ai + 1},${aLen} +${first.bi + 1},${bLen} @@`,
			...hunk.map((op) => `${op.kind}${op.text}`),
		);
		c = last + 1;
	}
	return `${lines.join("\n")}\n`;
}
