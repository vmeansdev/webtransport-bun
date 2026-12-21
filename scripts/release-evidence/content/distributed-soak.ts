import {
	arr,
	bool,
	ident,
	int,
	iso,
	lit,
	nul,
	nullable,
	num,
	obj,
	oneOf,
	path,
	type Schema,
	sha40,
	sha256,
	str,
	text,
} from "./schema-builders.ts";

export const distributedScale = obj(
	{
		createdAt: iso,
		bunVersion: ident(32),
		rustcVersion: nullable(text(200)),
		source: obj({
			sha: nullable(sha40),
			branch: nullable(ident(200)),
			commandLine: text(1000),
		}),
		loadClientEnv: obj({
			probeTimeoutMs: nullable(ident(16)),
			clientBinOverridden: bool,
		}),
		promotable: bool,
		acknowledgedReviewRequired: bool,
		// The campaign's own telemetry: numbers, flags and short identifiers
		// under camelCase names, typed by the telemetry schema below.
		transportPolicy: {
			t: "map",
			keys: /^[a-z][A-Za-z0-9]{0,63}$/,
			value: oneOf(num, bool, nul, ident(128)),
			maxKeys: 200,
		},
		authoritativeRssBaseline: oneOf(ident(64), num, nul),
		rssBaselinePolicy: oneOf(ident(200), nul, {
			t: "map",
			keys: /^[a-z][A-Za-z0-9]{0,63}$/,
			value: oneOf(num, bool, nul, ident(200)),
			maxKeys: 100,
		}),
		processIsolatedRss: oneOf(nul, telemetry(4)),
		config: telemetry(4),
		summary: telemetry(5),
	},
	[
		"rustcVersion",
		"authoritativeRssBaseline",
		"rssBaselinePolicy",
		"processIsolatedRss",
	],
);

/** Nested numeric telemetry: camelCase keys, numbers/flags/short identifiers,
 * bounded depth. Used only for the distributed-scale campaign record (not a
 * GA-blocking claim), whose summary is too large to enumerate field by field. */
function telemetry(depth: number): Schema {
	const leaf = oneOf(num, bool, nul, ident(256));
	if (depth === 0) return leaf;
	const inner = telemetry(depth - 1);
	return oneOf(leaf, arr(inner, 100_000), {
		t: "map",
		keys: /^(?:[a-z][A-Za-z0-9]{0,63}|\d{1,6}|[a-z][a-z0-9-]{0,63})$/,
		value: inner,
		maxKeys: 1000,
	});
}

const toolIdentity = obj({
	path: path(),
	version: text(200),
	versionSha256: sha256,
});
export const soakAggregate = obj({
	mode: lit("aggregate"),
	status: lit("pass"),
	segmentCount: int,
	expectedSegmentCount: int,
	candidateCommit: sha40,
	seed: ident(128),
	continuityTokenDigest: sha256,
	source: obj({ head: sha40, dirty: bool }),
	workflowSource: obj({ ref: nullable(ident(200)), sha: nullable(sha40) }),
	runnerType: ident(32),
	runnerMode: ident(32),
	runnerProfile: ident(64),
	rates: obj({ sessions: num, datagramsPerSec: num, streamsPerSec: num }),
	thresholds: obj({
		maxSessionErrors: num,
		maxDatagramErrors: num,
		maxStreamErrors: num,
		rssTrendMaxRel: num,
		rssTrendMinAbsMb: num,
		rssCeilMb: num,
		maxGapMs: num,
	}),
	debugKnobs: nullable(
		obj({ heapDebug: bool, heapDebugIntervalMs: num, committedAbortMb: num }),
	),
	h7Delivery: {
		t: "map",
		keys: [
			"datagramBatchRequested",
			"datagramBatchResolved",
			"payloadDeliveryRequested",
			"payloadDeliveryResolved",
			"diagnosticsEnabled",
		],
		value: oneOf(num, bool, nul, ident(64)),
		maxKeys: 5,
	},
	datagramsSent: num,
	datagramsReceived: num,
	deliveryRatio: num,
	toolchain: obj({
		bun: ident(64),
		rustc: text(200),
		cc: toolIdentity,
		cxx: toolIdentity,
	}),
	segments: arr(
		obj({
			index: int,
			file: str({
				kind: "pattern",
				pattern: /^soak-segment-\d{2}-of-\d{2}\.json$/,
				label: "segment file",
			}),
			finalStateHash: sha256,
			startedAtMs: num,
			endedAtMs: num,
			status: lit("pass", "fail"),
		}),
		1000,
	),
	totalDurationSeconds: num,
	aggregateHash: sha256,
});
