/**
 * Merge Bun LCOV reports written by separate test processes.
 *
 * Per source file: line hits (DA) are summed per line and LF/LH recomputed,
 * which is exact. Bun writes only function counts (FNF/FNH), so FNF is the
 * highest seen and FNH the highest any one report reached: a lower bound of
 * the union, since which functions ran is not recorded.
 */
type FileCoverage = { lines: Map<number, number>; fnf: number; fnh: number };

export function mergeLcov(reports: string[]): string {
	const files = new Map<string, FileCoverage>();
	for (const report of reports) {
		let current: FileCoverage | undefined;
		for (const line of report.split("\n")) {
			if (line.startsWith("SF:")) {
				const name = line.slice(3);
				current = files.get(name) ?? { lines: new Map(), fnf: 0, fnh: 0 };
				files.set(name, current);
				continue;
			}
			if (!current) continue;
			if (line.startsWith("DA:")) {
				const [no, hits] = line.slice(3).split(",").map(Number);
				if (no === undefined || hits === undefined) continue;
				current.lines.set(no, (current.lines.get(no) ?? 0) + hits);
			} else if (line.startsWith("FNF:")) {
				current.fnf = Math.max(current.fnf, Number(line.slice(4)));
			} else if (line.startsWith("FNH:")) {
				current.fnh = Math.max(current.fnh, Number(line.slice(4)));
			} else if (line === "end_of_record") {
				current = undefined;
			}
		}
	}
	const out: string[] = [];
	for (const name of [...files.keys()].sort()) {
		const file = files.get(name);
		if (!file) continue;
		const lines = [...file.lines].sort((a, b) => a[0] - b[0]);
		out.push("TN:", `SF:${name}`, `FNF:${file.fnf}`, `FNH:${file.fnh}`);
		for (const [no, hits] of lines) out.push(`DA:${no},${hits}`);
		out.push(
			`LF:${lines.length}`,
			`LH:${lines.filter(([, hits]) => hits > 0).length}`,
			"end_of_record",
		);
	}
	return `${out.join("\n")}\n`;
}
