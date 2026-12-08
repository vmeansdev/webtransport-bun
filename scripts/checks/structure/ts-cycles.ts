import { dirname, relative, resolve } from "node:path";
import { isTestOnlySource, listFiles, toPosix } from "./files.ts";
import { report } from "./report.ts";
import { ROOT } from "./root.ts";
import { collectTsImports } from "./ts-imports.ts";

function resolveToKnownFile(
	known: Set<string>,
	fromFile: string,
	specifier: string,
): string | null {
	if (!specifier.startsWith(".")) return null;
	const base = resolve(dirname(fromFile), specifier);
	const candidates = [
		base.replace(/\.js$/, ".ts"),
		`${base}.ts`,
		resolve(base, "index.ts"),
	];
	return candidates.find((candidate) => known.has(candidate)) ?? null;
}

function stronglyConnectedComponents(
	graph: Map<string, Set<string>>,
): string[][] {
	let counter = 0;
	const stack: string[] = [];
	const onStack = new Set<string>();
	const index = new Map<string, number>();
	const low = new Map<string, number>();
	const components: string[][] = [];
	const visit = (v: string): void => {
		index.set(v, counter);
		low.set(v, counter);
		counter += 1;
		stack.push(v);
		onStack.add(v);
		for (const w of graph.get(v) ?? []) {
			if (!index.has(w)) {
				visit(w);
				low.set(v, Math.min(low.get(v) as number, low.get(w) as number));
			} else if (onStack.has(w)) {
				low.set(v, Math.min(low.get(v) as number, index.get(w) as number));
			}
		}
		if (low.get(v) !== index.get(v)) return;
		const component: string[] = [];
		let w: string | undefined;
		do {
			w = stack.pop();
			if (w === undefined) break;
			onStack.delete(w);
			component.push(w);
		} while (w !== v);
		if (component.length > 1 || graph.get(v)?.has(v))
			components.push(component);
	};
	for (const v of graph.keys()) if (!index.has(v)) visit(v);
	return components;
}

export function checkTsRuntimeCycles(): void {
	const srcRoot = resolve(ROOT, "packages/webtransport/src");
	const files = listFiles(srcRoot, ".ts").filter(
		(f) => !isTestOnlySource(toPosix(relative(ROOT, f))),
	);
	const known = new Set(files);
	const graph = new Map<string, Set<string>>();
	for (const file of files) {
		const targets = new Set<string>();
		for (const edge of collectTsImports(srcRoot, file)) {
			if (edge.isTypeOnly) continue;
			const target = resolveToKnownFile(known, file, edge.specifier);
			if (target) targets.add(target);
		}
		graph.set(file, targets);
	}
	for (const component of stronglyConnectedComponents(graph)) {
		const members = component.map((f) => toPosix(relative(ROOT, f))).sort();
		report(
			members[0] as string,
			`is part of a runtime import cycle: ${members.join(", ")}. Break it by moving shared code into a lower-level module or by using "import type".`,
		);
	}
}
