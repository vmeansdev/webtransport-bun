import { expect, test } from "bun:test";
import { normalizeWasmEndpointOptions as normalize } from "../../src/wasm/options.js";

test("endpoint normalization distinguishes omitted settings from explicit false and zero", () => {
	const { limits: _limits, rateLimits: _rates, ...defaults } = normalize();
	expect(defaults).toStrictEqual({});
	const settings = {
		wtMaxSessions: 2,
		enable0Rtt: true,
		shareProcess0RttTicketStore: false,
		enableDynamicQpack: false,
		qpackMaxTableCapacity: 0,
		qpackBlockedStreams: 0,
		congestionControl: "low-latency",
	} as const;
	const {
		limits: _configuredLimits,
		rateLimits: _configuredRates,
		...configured
	} = normalize(settings);
	expect(configured).toStrictEqual(settings);
});
test("dynamic QPACK applies the preset only to unspecified fields", () => {
	expect(normalize({ enableDynamicQpack: true })).toMatchObject({
		qpackMaxTableCapacity: 4096,
		qpackBlockedStreams: 16,
	});
	const disabled = normalize({
		enableDynamicQpack: true,
		qpackMaxTableCapacity: 0,
	});
	expect(disabled.qpackMaxTableCapacity).toBe(0);
	expect(disabled).not.toHaveProperty("qpackBlockedStreams");
	expect(
		normalize({ qpackMaxTableCapacity: 64, qpackBlockedStreams: 0 }),
	).toMatchObject({ qpackMaxTableCapacity: 64, qpackBlockedStreams: 0 });
});
test("native rate names reach the engine under their WASM names", () => {
	const expected = {
		streamOpensPerSec: 3,
		streamOpensBurst: 4,
		datagramsIngressPerSec: 5,
		datagramsIngressBurst: 6,
	};
	const actual = normalize({
		rateLimits: {
			streamsPerSec: 3,
			streamsBurst: 4,
			datagramsPerSec: 5,
			datagramsBurst: 6,
		},
	});
	expect(actual.rateLimits).toMatchObject(expected);
	expect(normalize({ rateLimits: expected }).rateLimits).toEqual(
		actual.rateLimits,
	);
});

test("limits retain overrides and admission errors name the input spelling", () => {
	expect(
		normalize({ limits: { handshakeTimeoutMs: 1234, idleTimeoutMs: 9876 } })
			.limits,
	).toMatchObject({ handshakeTimeoutMs: 1234, idleTimeoutMs: 9876 });
	for (const key of ["streamsPerSec", "streamOpensPerSec"]) {
		expect(() => normalize({ rateLimits: { [key]: 0 } })).toThrow(
			`rateLimits.${key}`,
		);
	}
});
