import {
	isPlainOptionsObject,
	optionKeys,
	unknownOptionError,
} from "../shared/options/options.js";
import type { StreamSinkOptions } from "./sink.js";
import type { StreamSinkFraming } from "./sink-layout.js";

const STREAM_SINK_OPTION_KEYS = optionKeys<StreamSinkOptions>()([
	"ringBytes",
	"overflow",
	"framing",
	"clock",
	"backpressureTimeoutMs",
	"idleTimeoutMs",
]);
const STREAM_SINK_FRAMING_KEYS = optionKeys<StreamSinkFraming>()([
	"headerBytes",
	"lengthOffset",
	"lengthWidth",
	"endianness",
	"lengthIncludesHeader",
	"maxFrameBytes",
]);

/** Longest timer either backend can arm (`setTimeout`'s 2^31-1 ms ceiling). */
const MAX_SINK_TIMEOUT_MS = 0x7fff_ffff;

/**
 * Reject every malformed `openReadSink` option with `E_SINK_BAD_OPTIONS`,
 * before any buffer is allocated or native code is reached. Both the native
 * and the wasm sink call it, so an option means the same thing on both and is
 * never silently coerced (an unknown `overflow` must not quietly become
 * lossless blocking, a negative timeout must not quietly disable a deadline).
 */
export function validateStreamSinkOptions(opts: unknown): void {
	const bad = (msg: string): never => {
		throw new Error(`E_SINK_BAD_OPTIONS: ${msg}`);
	};
	if (opts === undefined) return;
	if (!isPlainOptionsObject(opts)) bad("options must be an object");
	const unknownKey = unknownOptionError(opts, STREAM_SINK_OPTION_KEYS);
	if (unknownKey !== null) bad(unknownKey);
	const o = opts as Record<string, unknown>;
	if (
		o.ringBytes !== undefined &&
		(typeof o.ringBytes !== "number" ||
			!Number.isFinite(o.ringBytes) ||
			o.ringBytes <= 0)
	)
		bad("ringBytes must be a positive number");
	if (
		o.overflow !== undefined &&
		o.overflow !== "block" &&
		o.overflow !== "drop-newest"
	)
		bad(`overflow must be "block" or "drop-newest", got ${String(o.overflow)}`);
	if (o.clock !== undefined && o.clock !== "monotonic" && o.clock !== "wall")
		bad(`clock must be "monotonic" or "wall", got ${String(o.clock)}`);
	const integerMs = (key: string, min: number): void => {
		const v = o[key];
		if (
			v !== undefined &&
			(typeof v !== "number" ||
				!Number.isInteger(v) ||
				v < min ||
				v > MAX_SINK_TIMEOUT_MS)
		)
			bad(`${key} must be an integer ${min}..${MAX_SINK_TIMEOUT_MS}`);
	};
	// A zero stall deadline has no meaning (native would replace it with the
	// default); zero idle deadline is the documented "off".
	integerMs("backpressureTimeoutMs", 1);
	integerMs("idleTimeoutMs", 0);
	const framing = o.framing;
	// Only an absent `framing` means "no framing": an explicit `null` is a
	// wrong type like any other, not a synonym for omitted.
	if (framing === undefined) return;
	if (!isPlainOptionsObject(framing)) bad("framing must be an object");
	const unknownFramingKey = unknownOptionError(
		framing,
		STREAM_SINK_FRAMING_KEYS,
		"framing",
	);
	if (unknownFramingKey !== null) bad(unknownFramingKey);
	const f = framing as Record<string, unknown>;
	// These cross into `u32` N-API fields; range rules beyond that (header
	// size, width fit, frame cap) stay with the native and wasm cutters.
	for (const key of ["headerBytes", "lengthOffset", "maxFrameBytes"] as const) {
		const value = f[key];
		if (
			typeof value !== "number" ||
			!Number.isInteger(value) ||
			value < 0 ||
			value > 0xffff_ffff
		)
			bad(`framing.${key} must be an integer 0..4294967295`);
	}
	if (![1, 2, 4, 8].includes(f.lengthWidth as number))
		bad("framing.lengthWidth must be 1, 2, 4, or 8");
	if (
		f.endianness !== undefined &&
		f.endianness !== "le" &&
		f.endianness !== "be"
	)
		bad(`framing.endianness must be "le" or "be", got ${String(f.endianness)}`);
	if (
		f.lengthIncludesHeader !== undefined &&
		typeof f.lengthIncludesHeader !== "boolean"
	)
		bad("framing.lengthIncludesHeader must be a boolean");
}
