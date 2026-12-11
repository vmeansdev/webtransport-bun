import { limitRangeError } from "../shared/options/limit-ranges.js";
import { E_INVALID_ARGUMENT, WebTransportError } from "../shared/errors.js";
import { congestionControlError } from "../shared/options/congestion-control.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownKeys,
} from "../shared/options/options.js";
import {
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	invalidOption,
	MAX_QPACK_BLOCKED_STREAMS,
	MAX_QPACK_TABLE_CAPACITY,
	NATIVE_RATE_LIMIT_NAMES,
	WASM_ENDPOINT_OPTION_KEYS,
	WASM_LIMITS_OPTION_KEYS,
	WASM_RATE_LIMIT_OPTION_KEYS,
	WASM_U32_MAX,
	type WasmEndpointOptions,
	type WasmNormalizedEndpointOptions,
	type WasmNormalizedLimits,
	type WasmRateLimitName,
} from "./options-defaults.js";

function normalizePositiveInteger(
	name: string,
	value: number,
	maximum = WASM_U32_MAX,
): number {
	if (!Number.isFinite(value) || !Number.isInteger(value)) {
		throw invalidOption(`${name} must be a finite integer`);
	}
	if (value <= 0) {
		throw invalidOption(`${name} must be a positive integer`);
	}
	if (value > maximum) {
		throw invalidOption(`${name} exceeds the supported WASM integer range`);
	}
	return value;
}

/**
 * One `limits` field: the range both engines share (`limit-ranges.ts`), then
 * the wasm engine's own u32 ceiling, which the wasm32 governor needs for the
 * fields with no shared ceiling.
 */
function normalizeLimit(
	key: keyof WasmNormalizedLimits,
	value: number | undefined,
): number {
	if (value === undefined) return DEFAULT_WASM_LIMITS[key];
	const error = limitRangeError(key, value);
	if (error !== null) throw invalidOption(error);
	if (value > WASM_U32_MAX) {
		throw invalidOption(
			`limits.${key} exceeds the supported WASM integer range`,
		);
	}
	return value;
}

/**
 * A QPACK setting over its cap is rejected, not clamped, as on the native
 * backend: advertising something other than what was asked for is a worse
 * answer than saying no.
 */
function normalizeQpackOption(
	name: string,
	value: number,
	maximum: number,
): number {
	if (!Number.isInteger(value) || value < 0 || value > maximum) {
		throw invalidOption(
			`${name} must be an integer between 0 and ${maximum}, got ${value}`,
		);
	}
	return value;
}

function assertLimitRelations(limits: WasmNormalizedLimits): void {
	if (limits.maxQueuedBytesPerStream > limits.maxQueuedBytesPerSession) {
		throw invalidOption(
			"limits.maxQueuedBytesPerStream must be <= limits.maxQueuedBytesPerSession",
		);
	}
	if (limits.maxQueuedBytesPerSession > limits.maxQueuedBytesGlobal) {
		throw invalidOption(
			"limits.maxQueuedBytesPerSession must be <= limits.maxQueuedBytesGlobal",
		);
	}
	if (limits.maxStreamsPerSessionBidi > limits.maxStreamsGlobal) {
		throw invalidOption(
			"limits.maxStreamsPerSessionBidi must be <= limits.maxStreamsGlobal",
		);
	}
	if (limits.maxStreamsPerSessionUni > limits.maxStreamsGlobal) {
		throw invalidOption(
			"limits.maxStreamsPerSessionUni must be <= limits.maxStreamsGlobal",
		);
	}
	if (limits.handshakeTimeoutMs > limits.idleTimeoutMs) {
		throw invalidOption(
			"limits.handshakeTimeoutMs must be <= limits.idleTimeoutMs",
		);
	}
}

function normalizeLimits(options: WasmEndpointOptions): WasmNormalizedLimits {
	const limits = Object.fromEntries(
		WASM_LIMITS_OPTION_KEYS.map((key) => [
			key,
			normalizeLimit(key, options.limits?.[key]),
		]),
	) as WasmNormalizedLimits;
	assertLimitRelations(limits);
	return limits;
}

function normalizeRateLimits(
	options: WasmEndpointOptions,
): WasmNormalizedEndpointOptions["rateLimits"] {
	const rateLimit = (name: WasmRateLimitName) => {
		const given = options.rateLimits;
		const nativeName = NATIVE_RATE_LIMIT_NAMES[name];
		const own = given?.[name];
		const alias = nativeName === undefined ? undefined : given?.[nativeName];
		if (own !== undefined && alias !== undefined) {
			throw invalidOption(
				`rateLimits.${name} and rateLimits.${nativeName} name the same limit; pass one`,
			);
		}
		const label = `rateLimits.${alias === undefined ? name : nativeName}`;
		return {
			label,
			value: normalizePositiveInteger(
				label,
				own ?? alias ?? DEFAULT_WASM_RATE_LIMITS[name],
			),
		};
	};
	const handshakesPerSec = rateLimit("handshakesPerSec");
	const handshakesBurst = rateLimit("handshakesBurst");
	const streamOpensPerSec = rateLimit("streamOpensPerSec");
	const streamOpensBurst = rateLimit("streamOpensBurst");
	const datagramsIngressPerSec = rateLimit("datagramsIngressPerSec");
	const datagramsIngressBurst = rateLimit("datagramsIngressBurst");
	for (const [rate, burst] of [
		[handshakesPerSec, handshakesBurst],
		[streamOpensPerSec, streamOpensBurst],
		[datagramsIngressPerSec, datagramsIngressBurst],
	] as const) {
		if (burst.value < rate.value) {
			throw invalidOption(`${burst.label} must be >= ${rate.label}`);
		}
	}
	return {
		handshakesPerSec: handshakesPerSec.value,
		handshakesBurst: handshakesBurst.value,
		streamOpensPerSec: streamOpensPerSec.value,
		streamOpensBurst: streamOpensBurst.value,
		datagramsIngressPerSec: datagramsIngressPerSec.value,
		datagramsIngressBurst: datagramsIngressBurst.value,
	};
}

function normalizeQpack(options: WasmEndpointOptions): {
	qpackMaxTableCapacity: number | undefined;
	qpackBlockedStreams: number | undefined;
} {
	// An explicit capacity wins over the boolean, an explicit `0` included:
	// naming a capacity is the more specific request, and naming zero asks for
	// static-only. The native backend resolves the pair the same way.
	let qpackMaxTableCapacity: number | undefined;
	let qpackBlockedStreams: number | undefined;
	if (options.qpackMaxTableCapacity !== undefined) {
		qpackMaxTableCapacity = normalizeQpackOption(
			"qpackMaxTableCapacity",
			options.qpackMaxTableCapacity,
			MAX_QPACK_TABLE_CAPACITY,
		);
	} else if (options.enableDynamicQpack) {
		qpackMaxTableCapacity = 4096;
	}
	if (options.qpackBlockedStreams !== undefined) {
		qpackBlockedStreams = normalizeQpackOption(
			"qpackBlockedStreams",
			options.qpackBlockedStreams,
			MAX_QPACK_BLOCKED_STREAMS,
		);
	} else if (qpackMaxTableCapacity !== undefined && qpackMaxTableCapacity > 0) {
		qpackBlockedStreams = 16;
	}
	return { qpackMaxTableCapacity, qpackBlockedStreams };
}

/**
 * Validate and default the endpoint options. Every failure (non-integer,
 * non-positive, over a ceiling, a cross-field or `rateLimits` burst < rate
 * violation, `wtMaxSessions`) throws `WebTransportError` with
 * `E_INVALID_ARGUMENT`, the code native uses for the same mistakes.
 */
export function normalizeWasmEndpointOptions(
	options: WasmEndpointOptions = {},
): WasmNormalizedEndpointOptions {
	return normalizeEndpointOptions(options, WASM_ENDPOINT_OPTION_KEYS);
}

/**
 * {@link normalizeWasmEndpointOptions} for an entry point whose options extend
 * the endpoint options: `allowedKeys` is that entry point's whole top-level
 * key list, so its own keys pass and unknown ones are refused here.
 */
export function normalizeEndpointOptions(
	options: WasmEndpointOptions,
	allowedKeys: readonly string[],
): WasmNormalizedEndpointOptions {
	assertKnownKeys(options, allowedKeys);
	assertFunctionOption(options.log, "log", false);
	assertKnownKeys(options.limits, WASM_LIMITS_OPTION_KEYS, "limits");
	assertKnownKeys(
		options.rateLimits,
		WASM_RATE_LIMIT_OPTION_KEYS,
		"rateLimits",
	);
	const limits = normalizeLimits(options);
	const rateLimits = normalizeRateLimits(options);

	let wtMaxSessions: number | undefined;
	if (options.wtMaxSessions !== undefined) {
		wtMaxSessions = normalizePositiveInteger(
			"wtMaxSessions",
			options.wtMaxSessions,
			256,
		);
	}

	assertBooleanOption(options.enable0Rtt, "enable0Rtt");
	assertBooleanOption(
		options.shareProcess0RttTicketStore,
		"shareProcess0RttTicketStore",
	);
	// It only chooses where 0-RTT tickets live, so without 0-RTT it does nothing.
	if (
		options.shareProcess0RttTicketStore === true &&
		options.enable0Rtt !== true
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: shareProcess0RttTicketStore requires enable0Rtt: true",
		);
	}
	assertBooleanOption(options.enableDynamicQpack, "enableDynamicQpack");
	assertBooleanOption(options.debug, "debug");
	const congestion = congestionControlError(options.congestionControl);
	if (congestion !== null) {
		throw new WebTransportError(E_INVALID_ARGUMENT, congestion);
	}
	const { enable0Rtt, shareProcess0RttTicketStore, enableDynamicQpack } =
		options;
	const { qpackMaxTableCapacity, qpackBlockedStreams } =
		normalizeQpack(options);

	return {
		limits,
		rateLimits,
		...(wtMaxSessions === undefined ? {} : { wtMaxSessions }),
		...(enable0Rtt === undefined ? {} : { enable0Rtt }),
		...(shareProcess0RttTicketStore === undefined
			? {}
			: { shareProcess0RttTicketStore }),
		...(qpackMaxTableCapacity === undefined ? {} : { qpackMaxTableCapacity }),
		...(qpackBlockedStreams === undefined ? {} : { qpackBlockedStreams }),
		...(enableDynamicQpack === undefined ? {} : { enableDynamicQpack }),
		...(options.congestionControl === undefined
			? {}
			: { congestionControl: options.congestionControl }),
	};
}
