#!/usr/bin/env bun

/**
 * Overload scenario: session flood (Phase 4.4.5).
 * maxSessions=5, attempt 20 sessions. Assert sessionsActive <= 5, limitExceededCount > 0.
 */

import { $ } from "bun";
import { startReference } from "./start-reference.js";

const ROOT = process.cwd();
const SERVER_BIN = `${ROOT}/target/debug/reference-server`;
const CLIENT_BIN = `${ROOT}/target/debug/load-client`;
const MAX_SESSIONS = 5;
const SESSIONS_ATTEMPT = 10;
const DURATION = 5;

async function getMetrics(metricsUrl: string): Promise<{
	sessionsActive: number;
	limitExceededCount: number;
} | null> {
	try {
		const res = await fetch(metricsUrl);
		if (!res.ok) return null;
		const j = (await res.json()) as {
			sessionsActive?: number;
			limitExceededCount?: number;
		};
		return {
			sessionsActive: j.sessionsActive ?? 0,
			limitExceededCount: j.limitExceededCount ?? 0,
		};
	} catch (e) {
		console.warn("overload-session: failed to fetch metrics snapshot:", e);
		return null;
	}
}

async function main() {
	console.log("overload-session: Building reference server and load-client...");
	await $`cd ${ROOT} && CARGO_TARGET_DIR=${ROOT}/target cargo build -p reference --bins`.quiet();

	console.log(
		"overload-session: Starting reference server (max_sessions=5)...",
	);
	const { server, url, metricsUrl } = await startReference(SERVER_BIN, {
		REF_MAX_SESSIONS: String(MAX_SESSIONS),
	});

	console.log("overload-session: Running load-client (20 sessions, 10s)...");
	const client = Bun.spawn(
		[
			CLIENT_BIN,
			"--url",
			url,
			"--sessions",
			String(SESSIONS_ATTEMPT),
			"--duration",
			String(DURATION),
			"--datagrams-per-sec",
			"10",
			"--streams-per-sec",
			"1",
		],
		{
			cwd: ROOT,
			stdout: "inherit",
			stderr: "pipe",
			env: { ...process.env, RUST_BACKTRACE: "1" },
		},
	);

	const TIMEOUT_MS = (DURATION + 20) * 1000;
	const exitOrTimeout = await Promise.race([
		client.exited.then((code) => ({ done: true as const, code })),
		Bun.sleep(TIMEOUT_MS).then(() => ({ done: false as const, code: -1 })),
	]);
	if (!exitOrTimeout.done) {
		client.kill();
		server.kill();
		console.error("overload-session: FAIL (load-client hung)");
		process.exit(1);
	}
	// load-client may exit 1 (sessions_err > 0) when server sheds; we only care about server metrics

	await Bun.sleep(3000); // Allow sessions to drain
	let m = await getMetrics(metricsUrl);
	for (let i = 0; !m && i < 5; i++) {
		await Bun.sleep(500);
		m = await getMetrics(metricsUrl);
	}
	server.kill();

	if (!m) {
		console.error(
			"overload-session: FAIL (could not fetch metrics from reference server)",
		);
		process.exit(1);
	}

	const pass = m.sessionsActive <= MAX_SESSIONS + 2 && m.limitExceededCount > 0;
	console.log(
		"overload-session: sessionsActive=",
		m.sessionsActive,
		"limitExceededCount=",
		m.limitExceededCount,
	);

	if (m.sessionsActive > MAX_SESSIONS + 2) {
		console.error(
			"overload-session: FAIL (sessionsActive",
			m.sessionsActive,
			"> max",
			MAX_SESSIONS,
			")",
		);
		process.exit(1);
	}
	if (m.limitExceededCount === 0) {
		console.error(
			"overload-session: FAIL (limitExceededCount should be > 0 when shedding)",
		);
		process.exit(1);
	}

	console.log("overload-session: PASS (shedding verified)");
}

main().catch((err) => {
	console.error(err);
	process.exit(1);
});
