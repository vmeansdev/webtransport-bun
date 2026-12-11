import { existsSync, realpathSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { E_INTERNAL, WebTransportError } from "../shared/errors.js";
import {
	type AddonCopyRegistry,
	candidateAddonPaths,
	detectLibc,
	moduleDirOf,
	NATIVE_ADDON_OVERRIDE_ENV,
	resolveNativeTarget,
	singleAddonCopy,
	unsupportedPlatformMessage,
} from "./native-loader.js";
import { configureReadGroup, type NativeReadGroup } from "./recv/read-group.js";
import type {
	StreamSinkHandle as StreamSinkHandleType,
	StreamSinkOptions as StreamSinkOptionsType,
} from "../sink/sink.js";
import type { BidiStream, RecvStream } from "./streams/streams.js";
import type {
	NativeAddon,
	NativeLoadFailure,
	NativeLoadResult,
	RequireLike,
} from "./addon-types.js";

// Anchored one directory up from src/native/addon.ts (or dist/native/addon.js)
// so ../prebuilds and ../../../crates/native resolve identically to src/index.ts.
const _require = createRequire(new URL("../index.js", import.meta.url));
const PLATFORM = process.platform;
const ARCH = process.arch;
const NATIVE_LIBC = detectLibc(
	PLATFORM,
	(process as unknown as { report?: Parameters<typeof detectLibc>[1] }).report,
	existsSync,
	ARCH,
);
const NATIVE_TARGET = resolveNativeTarget(PLATFORM, ARCH, NATIVE_LIBC);
const NATIVE_MODULE_DIR = resolve(
	moduleDirOf(fileURLToPath(import.meta.url)),
	"..",
);
const NATIVE_CANDIDATES = candidateAddonPaths({
	moduleDir: NATIVE_MODULE_DIR,
	platform: PLATFORM,
	arch: ARCH,
	libc: NATIVE_LIBC,
	env: process.env,
	exists: existsSync,
});

/** @internal */
export function tryLoadNativeAddon(
	requireFn: RequireLike,
	bases: string[],
	candidates: string[],
	explicitRequests: string[] = [],
): NativeLoadResult {
	const failures: NativeLoadFailure[] = [];
	for (const request of explicitRequests) {
		try {
			return { addon: requireFn(request) as NativeAddon, failures };
		} catch (err) {
			failures.push({
				request,
				message: err instanceof Error ? err.message : String(err),
			});
		}
	}
	if (explicitRequests.length > 0) {
		return { addon: undefined, failures };
	}
	for (const base of bases) {
		for (const candidate of candidates) {
			const request = `${base}/${candidate}`;
			try {
				return { addon: requireFn(request) as NativeAddon, failures };
			} catch (err) {
				failures.push({
					request,
					message: err instanceof Error ? err.message : String(err),
				});
			}
		}
	}
	return { addon: undefined, failures };
}

/** @internal */
export function nativeAddonOverrideRequestsFromEnv(
	envValue = process.env[NATIVE_ADDON_OVERRIDE_ENV],
): string[] {
	const trimmed = envValue?.trim();
	return trimmed ? [trimmed] : [];
}

/** @internal */
export function buildNativeAddonLoadErrorMessage(
	failures: NativeLoadFailure[],
	maxEntries = 6,
): string {
	if (failures.length === 0) {
		return "Native addon not loaded; no load attempts were recorded.";
	}
	const shown = failures.slice(0, maxEntries);
	const details = shown.map((f) => `- ${f.request}: ${f.message}`).join("\n");
	const omitted = failures.length - shown.length;
	const suffix = omitted > 0 ? `\n- ... and ${omitted} more attempt(s)` : "";
	return `Native addon not loaded. Candidate load errors:\n${details}${suffix}`;
}

// Shared by every copy of this module in the process (a second install of the
// package, or src next to dist), so all of them see the one loaded addon path.
const ADDON_COPY_REGISTRY: AddonCopyRegistry = ((
	globalThis as Record<symbol, AddonCopyRegistry | undefined>
)[Symbol.for("@webtransport-bun/webtransport.native-addon")] ??= {});

function realpathOrResolved(path: string): string {
	try {
		return realpathSync(path);
	} catch {
		return resolve(path);
	}
}

/** @internal */
export const requireNativeAddon: RequireLike = singleAddonCopy(
	_require,
	ADDON_COPY_REGISTRY,
	realpathOrResolved,
);

const nativeLoad = tryLoadNativeAddon(
	requireNativeAddon,
	[],
	[],
	NATIVE_CANDIDATES.paths,
);
/** @internal */
export const native = nativeLoad.addon as NativeAddon | undefined;
/** @internal */
export const nativeLoadFailures = nativeLoad.failures;
/** @internal */
export const nativeAddonPath = (): string | undefined =>
	ADDON_COPY_REGISTRY.path;
{
	// Cross-stream delivery (read-group.ts), on unless
	// WEBTRANSPORT_STREAM_READ_GROUP=0; an addon without the
	// class leaves every readable on the direct pull.
	const ReadGroup = (
		native as { StreamReadGroup?: new () => NativeReadGroup } | undefined
	)?.StreamReadGroup;
	configureReadGroup(ReadGroup ? () => new ReadGroup() : null);
}

/** @internal */
export function getNativeOrThrow(): NativeAddon {
	if (native) return native;
	if (!NATIVE_TARGET.supported && !NATIVE_CANDIDATES.overridden) {
		throw new WebTransportError(
			E_INTERNAL,
			unsupportedPlatformMessage(
				PLATFORM,
				ARCH,
				NATIVE_LIBC,
				NATIVE_TARGET.reason,
			),
		);
	}
	throw new Error(buildNativeAddonLoadErrorMessage(nativeLoadFailures));
}

/**
 * Open a native read sink on a native-backend stream (RFC_STREAM_SINK):
 * accepts the Node facade classes (BidiStream / RecvStream) and the W3C
 * incoming-stream wrappers a server session yields, all of which carry an
 * `openReadSink` method with the same contract.
 *
 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function openReadSink(
	stream:
		| BidiStream
		| RecvStream
		| { openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType },
	opts?: StreamSinkOptionsType,
): StreamSinkHandleType {
	if (
		typeof (stream as { openReadSink?: unknown }).openReadSink === "function"
	) {
		return (
			stream as {
				openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType;
			}
		).openReadSink(opts);
	}
	throw new Error(
		"E_SINK_BAD_OPTIONS: openReadSink requires a native readable stream",
	);
}

/** Client pool metrics (hits, misses, evictions). For tests when allowPooling is used. */
export function clientPoolMetricsSnapshot(): {
	hits: number;
	misses: number;
	evictIdle: number;
	evictBroken: number;
} {
	const native = getNativeOrThrow();
	const s = native.clientPoolMetricsSnapshot();
	return {
		hits: s.hits,
		misses: s.misses,
		evictIdle: (s as any).evictIdle ?? (s as any).evict_idle ?? 0,
		evictBroken: (s as any).evictBroken ?? (s as any).evict_broken ?? 0,
	};
}

/**
 * Force-return freed native allocator memory to the OS.
 *
 * Never required for correctness. Useful for long-lived servers after load
 * spikes and for memory evidence: the native allocator (mimalloc) retains
 * freed pages briefly for reuse, and this purges them immediately across the
 * native runtime threads. Returns false when the loaded addon predates the
 * capability.
 */
export function releaseNativeMemory(): boolean {
	const native = getNativeOrThrow();
	return native.releaseNativeMemory?.() ?? false;
}
