import type {
	FaultStats,
	UdpFaultProfile,
} from "../../../tools/interop/udp-fault-proxy.ts";
import { isObject } from "./proof-helpers.ts";

// Reviewed Playwright --list inventories. Never infer the required cases from
// the report under inspection, even when its stats agree with its own suites.
export const browserCases = new Map<
	string,
	{
		project: string;
		config: string;
		command: string;
		cases: [string, string][];
	}
>([
	[
		"chromium-native-interop",
		{
			project: "chromium-webtransport",
			config: "playwright.config.ts",
			command: "[redacted-host-path]",
			cases: [
				["cert-hash.pw.ts", "SPKI hash matches openssl SPKI hash"],
				[
					"cert-hash.pw.ts",
					"certificate hash matches openssl DER certificate hash",
				],
				["chromium-client.pw.ts", "connects and ready resolves"],
				["chromium-client.pw.ts", "round-trip datagrams with binary payload"],
				[
					"chromium-client.pw.ts",
					"bidi stream sends and receives multiple chunks",
				],
				[
					"compose-dashboard-security.pw.ts",
					"renders peer-controlled dashboard data as inert text",
				],
				["echo.pw.ts", "bidi stream echo via WebTransport"],
				["echo.pw.ts", "datagram echo via WebTransport"],
				["echo.pw.ts", "unidirectional stream echo via WebTransport"],
				[
					"edge-cases.pw.ts",
					"bidi writer.close before read still preserves close code and reason to server",
				],
				[
					"edge-cases.pw.ts",
					"client-initiated close code and reason propagate to server",
				],
				[
					"edge-cases.pw.ts",
					"close code and reason propagate on server-triggered close",
				],
				["edge-cases.pw.ts", "large bidi payload round-trips"],
				["edge-cases.pw.ts", "idle timeout closes inactive session"],
				[
					"h7-datagram-batch.pw.ts",
					"H7 batch=4 delivers a unique bounded Chromium burst",
				],
				["interop-expanded.pw.ts", "execution identity is the native addon"],
				[
					"interop-expanded.pw.ts",
					"reconnect storm: rapid connect/close cycles complete without hang",
				],
				[
					"interop-expanded.pw.ts",
					"mixed stream/datagram concurrency: bidi + uni + datagrams in parallel",
				],
				[
					"interop-expanded.pw.ts",
					"close with code and reason propagates to client",
				],
				[
					"interop-expanded.pw.ts",
					"getStats returns connection stats when available",
				],
				[
					"interop-expanded.pw.ts",
					"stream reset: writable.abort does not crash session",
				],
				[
					"interop-expanded.pw.ts",
					"stream reset code round-trips through the WT_APPLICATION_ERROR remap",
				],
			],
		},
	],
	[
		"chromium-wasm-interop",
		{
			project: "chromium-webtransport-wasm",
			config: "playwright.wasm.config.ts",
			command: "WT_IDLE_TIMEOUT_MS=60000 bun run wasm-server.ts",
			cases: [
				["wasm-server.spec.ts", "execution identity is WASM under Bun"],
				[
					"wasm-server.spec.ts",
					"datagram echo via native WebTransport -> wasm server",
				],
				[
					"wasm-server.spec.ts",
					"bidi stream echo via native WebTransport -> wasm server",
				],
				[
					"wasm-server.spec.ts",
					"unidirectional stream echo via native WebTransport -> wasm server",
				],
				[
					"wasm-server.spec.ts",
					"eight consecutive Chromium reconnects complete against the WASM server",
				],
				[
					"wasm-server.spec.ts",
					"server close code and reason reach Chromium from the wasm server",
				],
				[
					"wasm-server.spec.ts",
					"more client streams than the server's session window all open",
				],
				[
					"wasm-server.spec.ts",
					"stream reset code round-trips from the wasm server through the remap",
				],
			],
		},
	],
	[
		"fault-matrix",
		{
			project: "chromium-seeded-udp-faults",
			config: "playwright.fault.config.ts",
			command: "bun run prepare-certs.ts && bun run addon-server.ts",
			cases: [
				[
					"fault-matrix.spec.ts",
					"seeded UDP fault matrix recovers without privileged network mutation",
				],
			],
		},
	],
]);

export function validBrowserConfig(id: string, config: unknown) {
	const lane = browserCases.get(id);
	if (
		!lane ||
		!isObject(config) ||
		!Array.isArray(config.projects) ||
		config.projects.length !== 1
	)
		return false;
	const [project] = config.projects;
	const server = config.webServer;
	if (
		!isObject(project) ||
		project.id !== lane.project ||
		project.name !== lane.project ||
		config.configFile !== `<repo>/tools/interop/${lane.config}` ||
		!isObject(server) ||
		server.reuseExistingServer !== false ||
		server.command !== lane.command
	)
		return false;
	// The native runner launches the absolute Bun path, removed by the privacy
	// sanitizer. Pin the remaining native-specific server identity as well.
	return (
		id !== "chromium-native-interop" ||
		(server.name === "interop-webserver" &&
			isObject(server.env) &&
			server.env.WT_IDLE_TIMEOUT_MS === "5000")
	);
}

export function consistentPackets(
	profile: UdpFaultProfile,
	stats: Record<string, unknown>,
): boolean {
	const {
		seen,
		forwarded,
		dropped,
		duplicated,
		reordered,
		delayed,
		blackHoled,
		burstDropped,
	} = stats as unknown as FaultStats;
	if (
		![
			seen,
			forwarded,
			dropped,
			duplicated,
			reordered,
			delayed,
			blackHoled,
			burstDropped,
		].every((n) => Number.isSafeInteger(n) && n >= 0)
	)
		return false;
	if (profile.burstLoss) {
		// For a direction with k packets, clamp(k - prefix, 0, width) packets drop.
		// Minimize by using both free prefixes then filling just one burst.
		// Maximum either fills one burst or pays both prefixes to enter both bursts.
		const prefix = profile.burstLoss.startPacket - 1;
		const width = profile.burstLoss.packetCount;
		const both = Math.max(0, seen - 2 * prefix);
		const minimum = Math.min(width, both);
		const maximum = Math.max(
			Math.min(width, seen - prefix),
			Math.min(2 * width, both),
		);
		if (burstDropped < minimum || burstDropped > maximum) return false;
	}

	const sent = seen - dropped;
	return (
		seen > 0 &&
		sent > 0 &&
		forwarded - duplicated === sent &&
		duplicated <= sent &&
		reordered <= sent &&
		delayed <= sent &&
		(!duplicated || !!profile.duplicateRate) &&
		(!reordered || !!profile.reorderRate) &&
		delayed === (profile.delayMs ? sent : reordered) &&
		(!blackHoled || !!profile.blackHole) &&
		(!burstDropped ||
			(!!profile.burstLoss &&
				burstDropped <= 2 * profile.burstLoss.packetCount)) &&
		(profile.lossRate
			? !blackHoled && !burstDropped
			: dropped === blackHoled + burstDropped)
	);
}
