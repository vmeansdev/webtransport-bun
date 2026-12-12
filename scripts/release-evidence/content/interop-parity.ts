import { platform } from "./commands.ts";
import {
	arr,
	bool,
	ident,
	int,
	iso,
	lit,
	log,
	nullable,
	num,
	obj,
	oneOf,
	path,
	sha40,
	sha256,
	str,
	text,
} from "./schema-builders.ts";

// The v1 producer wrote base64 pins. The v2 producer emits lowercase hex.
const iwaFingerprint = oneOf(sha256, str({ kind: "base64", bytes: 32 }));

export const iwaEvidence = obj(
	{
		schemaVersion: int,
		status: lit("passed"),
		startedAt: iso,
		finishedAt: iso,
		executionIdentity: lit("browser-iwa-direct-sockets"),
		origin: str({
			kind: "pattern",
			pattern: /^isolated-app:\/\/[a-z2-7]{56}\/?$/,
			label: "IWA origin",
		}),
		protocol: lit("isolated-app:"),
		crossOriginIsolated: bool,
		directSockets: bool,
		functional: obj({
			datagram: ident(64),
			bidi: ident(64),
			uni: ident(64),
			resetCode: int,
			stopSendingCode: int,
			peerClose: obj({ code: int, reason: text(200) }, ["reason"]),
		}),
		reconnects: arr(obj({ attempt: int, payload: ident(64) }), 16),
		certificateRotation: obj({
			oldPinRejected: bool,
			oldHash: iwaFingerprint,
			newHash: iwaFingerprint,
			payload: ident(64),
		}),
		browser: text(400),
		sourceCommit: sha40,
		signedBundlePath: path(),
		signedBundleSha256: sha256,
		unsignedBundlePath: path(),
		unsignedBundleSha256: sha256,
		browserVersion: ident(64),
		browserChannel: lit("playwright-chromium", "chrome-beta"),
		browserExecutable: nullable(path()),
		localNetworkPermission: ident(64),
		playwrightVersion: ident(32),
	},
	[
		"startedAt",
		"finishedAt",
		"origin",
		"browser",
		"signedBundlePath",
		"unsignedBundlePath",
		"browserExecutable",
		"localNetworkPermission",
		"playwrightVersion",
		"unsignedBundleSha256",
		"browserVersion",
	],
);

/** tools/interop/tests/fault-matrix.spec.ts output (UdpFaultProfile /
 * FaultStats from tools/interop/udp-fault-proxy.ts). */
const faultProfile = obj(
	{
		name: ident(64),
		seed: int,
		lossRate: num,
		duplicateRate: num,
		reorderRate: num,
		delayMs: num,
		jitterMs: num,
		reorderExtraMs: num,
		burstLoss: obj({ startPacket: int, packetCount: int }),
		blackHole: obj({ startMs: num, durationMs: num }),
	},
	[
		"lossRate",
		"duplicateRate",
		"reorderRate",
		"delayMs",
		"jitterMs",
		"reorderExtraMs",
		"burstLoss",
		"blackHole",
	],
);
export const faultMatrixEvidence = obj(
	{
		schemaVersion: int,
		status: lit("running", "passed", "failed"),
		sourceCommit: oneOf(sha40, lit("local-unbound")),
		startedAt: iso,
		finishedAt: iso,
		scenarios: arr(
			obj({
				profile: faultProfile,
				stats: obj({
					seen: int,
					forwarded: int,
					dropped: int,
					duplicated: int,
					delayed: int,
					reordered: int,
					blackHoled: int,
					burstDropped: int,
				}),
				payload: ident(128),
				durationMs: num,
			}),
			100,
		),
		error: log(64 * 1024),
	},
	["finishedAt", "error"],
);

/** scripts/parity-evidence.ts output: release.yml's parity record, attached to
 * every release. The raw JUnit report is digest-only (Bun writes the host name
 * into it). */
const parityCase = obj({
	describe: arr(text(300), 16),
	name: text(300),
	status: lit("passed", "failed", "skipped", "todo"),
	line: int,
	durationMs: num,
});
const paritySuite = obj({
	file: path(200),
	tests: int,
	passed: int,
	failed: int,
	skipped: int,
	durationMs: num,
	cases: arr(parityCase, 2000),
});
const parityBackend = obj({
	backend: lit("native", "wasm"),
	passed: bool,
	problems: arr(text(400), 200),
	command: arr(text(400), 64),
	env: obj(
		{
			WEBTRANSPORT_PARITY_BACKEND: lit("native", "wasm"),
			WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: lit("1"),
			WEBTRANSPORT_REQUIRE_WASM: lit("1"),
		},
		["WEBTRANSPORT_REQUIRE_WASM"],
	),
	exitCode: int,
	startedAt: iso,
	finishedAt: iso,
	durationMs: num,
	reporter: obj({ format: lit("junit"), bytes: int, sha256 }),
	totals: obj({ tests: int, passed: int, failed: int, skipped: int }),
	suites: arr(paritySuite, 100),
});
export const parityEvidence = obj({
	schemaVersion: int,
	suite: lit("parity"),
	passed: bool,
	commit: sha40,
	ref: ident(100),
	generatedAt: iso,
	platform,
	toolchain: obj({ name: lit("bun"), version: ident(64) }),
	expectedSuites: arr(path(200), 100),
	backends: arr(parityBackend, 2),
});
