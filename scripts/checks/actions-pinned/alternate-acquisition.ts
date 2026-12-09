import { type StepBlock, stepScalar } from "./workflow-blocks.ts";

export function usesAlternateAcquisition(
	steps: StepBlock[],
	allCommands: Array<{ command: string; step: StepBlock }>,
): boolean {
	const alternateAcquisition = allCommands.some(({ command }) => {
		if (/\b(?:curl|wget)\b/.test(command)) return true;
		if (/\bgh\s+release\s+download\b/.test(command)) return true;
		if (/\bapi\.github\.com\/.*releases\b/.test(command)) return true;
		if (/\bgh\s+api\b/.test(command) && !/\/actions\/runs\//.test(command)) {
			return true;
		}
		return false;
	});
	const allowedActions = [
		"actions/download-artifact",
		"actions/checkout",
		"oven-sh/setup-bun",
		"actions/setup-node",
		"denoland/setup-deno",
	];
	const alternateAction = steps.some((step) => {
		const uses = stepScalar(step, "uses");
		if (!uses) return false;
		if (uses.startsWith("./") || uses.startsWith("docker://")) return true;
		const action = uses.slice(0, uses.lastIndexOf("@"));
		return !allowedActions.includes(action);
	});
	return alternateAcquisition || alternateAction;
}
