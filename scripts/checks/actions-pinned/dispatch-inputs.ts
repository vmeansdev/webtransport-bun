import { type JobBlock, stepBlocks } from "./workflow-blocks.ts";

function interpolatesDispatchInputs(run: string): boolean {
	// Actions evaluates expressions anywhere in shell source. A quoted brace
	// can occur inside an expression (e.g. format()), so skip string literals
	// when finding its closing braces.
	for (const match of run.matchAll(
		/\$\{\{((?:'(?:''|[^'])*'|[^'}]|}(?!}))*?)}}/g,
	)) {
		const expression = (match[1] ?? "")
			.replace(/\[\s*'(event|inputs)'\s*\]/gi, ".$1")
			.replace(/'(?:''|[^'])*'/g, "''")
			.replace(/\s*\.\s*/g, ".");
		if (/(?:^|[^\w.-])(?:github\.event\.)?inputs\b/i.test(expression)) {
			return true;
		}
	}
	return false;
}

export function validateDispatchInputs(
	lines: string[],
	jobs: JobBlock[],
	add: (line: number, message: string) => void,
): void {
	// Read the actual run scalar: YAML may fold it, quote it, reuse it through
	// an alias or spell the step as a flow mapping. Names and env are separate.
	type Workflow = {
		jobs?: Record<string, { steps?: Array<{ run?: unknown }> }>;
	};
	let workflow: Workflow | null;
	try {
		workflow = Bun.YAML.parse(lines.join("\n")) as Workflow | null;
	} catch {
		add(0, "cannot inspect inputs in invalid workflow YAML");
		return;
	}
	for (const [name, job] of Object.entries(workflow?.jobs ?? {})) {
		if (!Array.isArray(job?.steps)) continue;
		const block = jobs.find((block) => block.name === name);
		const steps = block ? stepBlocks(lines, block) : [];
		for (const [index, step] of job.steps.entries()) {
			if (
				typeof step?.run !== "string" ||
				!interpolatesDispatchInputs(step.run)
			)
				continue;
			add(
				steps[index]?.start ?? block?.start ?? 0,
				`job ${name} step ${index + 1}: workflow_dispatch inputs must pass through step env, not shell run source`,
			);
		}
	}
}
