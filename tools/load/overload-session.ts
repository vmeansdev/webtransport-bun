#!/usr/bin/env bun
import { $ } from "bun";
import { awaitWithTimeout } from "./distributed-scale.ts";
import { exerciseOverload } from "./overload-evidence.ts";
import { startReference } from "./start-reference.js";

async function main() {
	await $`CARGO_TARGET_DIR=${process.cwd()}/target cargo build --locked -p reference --bins`;
	const { server, url, metricsUrl } = await startReference(
		process.cwd() + "/target/debug/reference-server",
		{ REF_MAX_SESSIONS: "5" },
	);
	try {
		await exerciseOverload("reference", url, 10, 5, async () => {
			const response = await fetch(metricsUrl, {
				signal: AbortSignal.timeout(2000),
			});
			if (!response.ok) throw Error("reference metrics unavailable");
			return response.json();
		});
	} finally {
		server.kill("SIGKILL");
		await awaitWithTimeout("reference exit", server.exited, 5000);
	}
	console.log("overload-session: PASS (shedding verified)");
}
main().catch((e) => {
	console.error(e);
	process.exit(1);
});
