import { relative } from "node:path";
import { OPERATIONS_PATH, ROOT } from "./inputs.ts";
import { readText, report } from "./report.ts";
import { SERVER_WORKERS_ENV } from "./runtime-contract.ts";

/** The operations guide must keep the worker count among supported settings. */
export function checkServerWorkersDocs(): void {
	const operations = readText(OPERATIONS_PATH);
	if (operations === undefined) return;
	const section = (title: string) =>
		operations.split(/^## /m).find((part) => part.startsWith(`${title}\n`));
	if (!section("Native server threads")?.includes(SERVER_WORKERS_ENV)) {
		report(
			relative(ROOT, OPERATIONS_PATH),
			`must document the supported ${SERVER_WORKERS_ENV} under "Native server threads"`,
		);
	}
	if (section("Unsupported tuning knobs")?.includes(SERVER_WORKERS_ENV)) {
		report(
			relative(ROOT, OPERATIONS_PATH),
			`lists the supported ${SERVER_WORKERS_ENV} under "Unsupported tuning knobs"`,
		);
	}
}
