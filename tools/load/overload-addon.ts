#!/usr/bin/env bun
import { $ } from "bun";
import {
	__TESTING__,
	createServer,
} from "../../packages/webtransport/src/index.ts";
import { awaitWithTimeout } from "./distributed-scale.ts";
import { attachProbeEcho } from "./load-addon.ts";
import { exerciseOverload } from "./overload-evidence.ts";

async function main() {
	await $`CARGO_TARGET_DIR=${process.cwd()}/target cargo build --locked -p reference --bin load-client`;
	const server = createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		limits: { maxSessions: 5 },
		onSession: attachProbeEcho,
	});
	try {
		await exerciseOverload(
			"addon",
			"https://127.0.0.1:" + server.address.port,
			20,
			8,
			async () => __TESTING__.serverInternals(server).metricsSnapshot(),
		);
	} finally {
		await awaitWithTimeout("overload server close", server.close(), 10000);
	}
	console.log("overload-addon: PASS (shedding verified)");
}
main().catch((e) => {
	console.error(e);
	process.exit(1);
});
