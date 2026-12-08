import {
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	HOST_TIMER_MAX_MS,
	invalidOption,
	MAX_STREAMS_PER_SESSION,
	WASM_U32_MAX,
	type WasmEndpointOptions,
	type WasmNormalizedEndpointOptions,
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
		const range =
			maximum === HOST_TIMER_MAX_MS
				? "host timer"
				: maximum === MAX_STREAMS_PER_SESSION
					? `stream limit (<= ${MAX_STREAMS_PER_SESSION})`
					: "WASM integer";
		throw invalidOption(`${name} exceeds the supported ${range} range`);
	}
	return value;
}

function normalizeNonNegativeInteger(
	name: string,
	value: number,
	maximum = WASM_U32_MAX,
): number {
	if (!Number.isFinite(value) || !Number.isInteger(value)) {
		throw invalidOption(`${name} must be a finite integer`);
	}
	if (value < 0) {
		throw invalidOption(`${name} must be a non-negative integer`);
	}
	if (value > maximum) {
		throw invalidOption(`${name} exceeds the supported WASM integer range`);
	}
	return value;
}

function assertLimitRelations(
	limits: WasmNormalizedEndpointOptions["limits"],
): void {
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

function normalizeLimits(
	options: WasmEndpointOptions,
): WasmNormalizedEndpointOptions["limits"] {
	const limits = {
		maxSessions: normalizePositiveInteger(
			"limits.maxSessions",
			options.limits?.maxSessions ?? DEFAULT_WASM_LIMITS.maxSessions,
		),
		maxHandshakesInFlight: normalizePositiveInteger(
			"limits.maxHandshakesInFlight",
			options.limits?.maxHandshakesInFlight ??
				DEFAULT_WASM_LIMITS.maxHandshakesInFlight,
		),
		maxStreamsPerSessionBidi: normalizePositiveInteger(
			"limits.maxStreamsPerSessionBidi",
			options.limits?.maxStreamsPerSessionBidi ??
				DEFAULT_WASM_LIMITS.maxStreamsPerSessionBidi,
			MAX_STREAMS_PER_SESSION,
		),
		maxStreamsPerSessionUni: normalizePositiveInteger(
			"limits.maxStreamsPerSessionUni",
			options.limits?.maxStreamsPerSessionUni ??
				DEFAULT_WASM_LIMITS.maxStreamsPerSessionUni,
			MAX_STREAMS_PER_SESSION,
		),
		maxStreamsGlobal: normalizePositiveInteger(
			"limits.maxStreamsGlobal",
			options.limits?.maxStreamsGlobal ?? DEFAULT_WASM_LIMITS.maxStreamsGlobal,
		),
		maxDatagramSize: normalizePositiveInteger(
			"limits.maxDatagramSize",
			options.limits?.maxDatagramSize ?? DEFAULT_WASM_LIMITS.maxDatagramSize,
		),
		maxQueuedBytesGlobal: normalizePositiveInteger(
			"limits.maxQueuedBytesGlobal",
			options.limits?.maxQueuedBytesGlobal ??
				DEFAULT_WASM_LIMITS.maxQueuedBytesGlobal,
		),
		maxQueuedBytesPerSession: normalizePositiveInteger(
			"limits.maxQueuedBytesPerSession",
			options.limits?.maxQueuedBytesPerSession ??
				DEFAULT_WASM_LIMITS.maxQueuedBytesPerSession,
		),
		maxQueuedBytesPerStream: normalizePositiveInteger(
			"limits.maxQueuedBytesPerStream",
			options.limits?.maxQueuedBytesPerStream ??
				DEFAULT_WASM_LIMITS.maxQueuedBytesPerStream,
		),
		backpressureTimeoutMs: normalizePositiveInteger(
			"limits.backpressureTimeoutMs",
			options.limits?.backpressureTimeoutMs ??
				DEFAULT_WASM_LIMITS.backpressureTimeoutMs,
			HOST_TIMER_MAX_MS,
		),
		handshakeTimeoutMs: normalizePositiveInteger(
			"limits.handshakeTimeoutMs",
			options.limits?.handshakeTimeoutMs ??
				DEFAULT_WASM_LIMITS.handshakeTimeoutMs,
			HOST_TIMER_MAX_MS,
		),
		idleTimeoutMs: normalizePositiveInteger(
			"limits.idleTimeoutMs",
			options.limits?.idleTimeoutMs ?? DEFAULT_WASM_LIMITS.idleTimeoutMs,
			HOST_TIMER_MAX_MS,
		),
	} as const;

	assertLimitRelations(limits);
	return limits;
}

function normalizeRateLimits(
	options: WasmEndpointOptions,
): WasmNormalizedEndpointOptions["rateLimits"] {
	const rateLimits = {
		handshakesPerSec: normalizePositiveInteger(
			"rateLimits.handshakesPerSec",
			options.rateLimits?.handshakesPerSec ??
				DEFAULT_WASM_RATE_LIMITS.handshakesPerSec,
		),
		handshakesBurst: normalizePositiveInteger(
			"rateLimits.handshakesBurst",
			options.rateLimits?.handshakesBurst ??
				DEFAULT_WASM_RATE_LIMITS.handshakesBurst,
		),
		streamOpensPerSec: normalizePositiveInteger(
			"rateLimits.streamOpensPerSec",
			options.rateLimits?.streamOpensPerSec ??
				DEFAULT_WASM_RATE_LIMITS.streamOpensPerSec,
		),
		streamOpensBurst: normalizePositiveInteger(
			"rateLimits.streamOpensBurst",
			options.rateLimits?.streamOpensBurst ??
				DEFAULT_WASM_RATE_LIMITS.streamOpensBurst,
		),
		datagramsIngressPerSec: normalizePositiveInteger(
			"rateLimits.datagramsIngressPerSec",
			options.rateLimits?.datagramsIngressPerSec ??
				DEFAULT_WASM_RATE_LIMITS.datagramsIngressPerSec,
		),
		datagramsIngressBurst: normalizePositiveInteger(
			"rateLimits.datagramsIngressBurst",
			options.rateLimits?.datagramsIngressBurst ??
				DEFAULT_WASM_RATE_LIMITS.datagramsIngressBurst,
		),
	} as const;

	if (rateLimits.handshakesBurst < rateLimits.handshakesPerSec) {
		throw invalidOption(
			"rateLimits.handshakesBurst must be >= rateLimits.handshakesPerSec",
		);
	}
	if (rateLimits.streamOpensBurst < rateLimits.streamOpensPerSec) {
		throw invalidOption(
			"rateLimits.streamOpensBurst must be >= rateLimits.streamOpensPerSec",
		);
	}
	if (rateLimits.datagramsIngressBurst < rateLimits.datagramsIngressPerSec) {
		throw invalidOption(
			"rateLimits.datagramsIngressBurst must be >= rateLimits.datagramsIngressPerSec",
		);
	}

	return rateLimits;
}

function normalizeQpack(options: WasmEndpointOptions): {
	enableDynamicQpack: boolean | undefined;
	qpackMaxTableCapacity: number | undefined;
	qpackBlockedStreams: number | undefined;
} {
	const enableDynamicQpack =
		options.enableDynamicQpack === undefined
			? undefined
			: Boolean(options.enableDynamicQpack);
	// An explicit capacity wins over the boolean, an explicit `0` included:
	// naming a capacity is the more specific request, and naming zero asks for
	// static-only. The native backend resolves the pair the same way.
	let qpackMaxTableCapacity: number | undefined;
	let qpackBlockedStreams: number | undefined;
	if (options.qpackMaxTableCapacity !== undefined) {
		qpackMaxTableCapacity = Math.min(
			65536,
			normalizeNonNegativeInteger(
				"qpackMaxTableCapacity",
				options.qpackMaxTableCapacity,
			),
		);
	} else if (enableDynamicQpack) {
		qpackMaxTableCapacity = 4096;
	}
	if (options.qpackBlockedStreams !== undefined) {
		qpackBlockedStreams = Math.min(
			128,
			normalizeNonNegativeInteger(
				"qpackBlockedStreams",
				options.qpackBlockedStreams,
			),
		);
	} else if (qpackMaxTableCapacity !== undefined && qpackMaxTableCapacity > 0) {
		qpackBlockedStreams = 16;
	}

	return { enableDynamicQpack, qpackMaxTableCapacity, qpackBlockedStreams };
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

	let enable0Rtt: boolean | undefined;
	if (options.enable0Rtt !== undefined) {
		enable0Rtt = Boolean(options.enable0Rtt);
	}
	let shareProcess0RttTicketStore: boolean | undefined;
	if (options.shareProcess0RttTicketStore !== undefined) {
		shareProcess0RttTicketStore = Boolean(options.shareProcess0RttTicketStore);
	}

	const { enableDynamicQpack, qpackMaxTableCapacity, qpackBlockedStreams } =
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
