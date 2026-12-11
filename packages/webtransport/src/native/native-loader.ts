import { dirname, resolve } from "node:path";

export const NATIVE_ADDON_OVERRIDE_ENV = "WEBTRANSPORT_NATIVE_ADDON_PATH";

export const SUPPORTED_NATIVE_TARGETS = [
	"darwin-arm64",
	"darwin-x64",
	"linux-x64-gnu",
	"win32-x64-msvc",
] as const;

export const COMPATIBILITY_DOC_URL =
	"https://github.com/vmeansdev/webtransport-bun/blob/main/docs/COMPATIBILITY.md";

export type NativeLibc = "glibc" | "musl";

export type NativeTargetResult =
	| { supported: true; target: (typeof SUPPORTED_NATIVE_TARGETS)[number] }
	| { supported: false; reason: string };

export type NativeCandidates = {
	/** Absolute paths, in the order they must be tried. */
	paths: string[];
	/** True when the explicit override env var supplied the only candidate. */
	overridden: boolean;
	/** True when the repository development directory is among the paths. */
	inWorkspace: boolean;
};

type ProcessReportLike = {
	getReport?: () => { header?: { glibcVersionRuntime?: unknown } };
};

/**
 * Glibc vs musl for Linux; null elsewhere. Never throws: when nothing says
 * otherwise it answers glibc and lets dlopen decide.
 */
export function detectLibc(
	platform: string,
	report: ProcessReportLike | undefined,
	exists: (path: string) => boolean,
	arch: string,
): NativeLibc | null {
	if (platform !== "linux") return null;
	try {
		const header = report?.getReport?.()?.header;
		if (header && typeof header.glibcVersionRuntime === "string") {
			return "glibc";
		}
		const muslArch = arch === "arm64" ? "aarch64" : "x86_64";
		if (exists(`/lib/ld-musl-${muslArch}.so.1`)) return "musl";
	} catch {
		// Detection is best-effort.
	}
	return "glibc";
}

export function resolveNativeTarget(
	platform: string,
	arch: string,
	libc: NativeLibc | null,
): NativeTargetResult {
	if (platform === "darwin" && (arch === "arm64" || arch === "x64")) {
		return { supported: true, target: `darwin-${arch}` };
	}
	if (platform === "linux" && arch === "x64") {
		if (libc === "musl") {
			return {
				supported: false,
				reason: "musl libc (Alpine) is not shipped; only glibc is supported",
			};
		}
		return { supported: true, target: "linux-x64-gnu" };
	}
	if (platform === "win32" && arch === "x64") {
		return { supported: true, target: "win32-x64-msvc" };
	}
	return {
		supported: false,
		reason: `no prebuilt addon is shipped for ${platform}-${arch}`,
	};
}

export function unsupportedPlatformMessage(
	platform: string,
	arch: string,
	libc: NativeLibc | null,
	reason: string,
): string {
	const detected = libc
		? `${platform}-${arch} (${libc})`
		: `${platform}-${arch}`;
	return (
		`Native addon not loaded: unsupported platform ${detected}: ${reason}. ` +
		`Supported native targets: ${SUPPORTED_NATIVE_TARGETS.join(", ")}. ` +
		`The /wasm, /portable and /sink-reader entry points do not need the native addon. ` +
		`See ${COMPATIBILITY_DOC_URL}`
	);
}

/**
 * The repository development directory (crates/native) is only trusted when
 * the module runs from the repository itself: no `node_modules` segment in its
 * own path, and the workspace's native crate manifest exists where the layout
 * says it should. A symlinked workspace install resolves to the real
 * repository path, so it still counts as the workspace.
 */
export function isWorkspaceLayout(
	moduleDir: string,
	exists: (path: string) => boolean,
): boolean {
	if (moduleDir.split(/[\\/]/).includes("node_modules")) return false;
	return exists(resolve(moduleDir, "../../../crates/native/Cargo.toml"));
}

export const legacyDevBinaries = (platform: string, arch: string) => [
	`webtransport-native.${platform}-${arch}.node`,
	`webtransport-native.${platform}-${arch}-msvc.node`,
	`webtransport-native.${platform}-${arch}-gnu.node`,
	`webtransport-native.${platform}-${arch}-musl.node`,
];

export function candidateAddonPaths(opts: {
	moduleDir: string;
	platform: string;
	arch: string;
	libc: NativeLibc | null;
	env: Record<string, string | undefined>;
	exists: (path: string) => boolean;
}): NativeCandidates {
	const override = opts.env[NATIVE_ADDON_OVERRIDE_ENV]?.trim();
	if (override) {
		return { paths: [override], overridden: true, inWorkspace: false };
	}
	const paths: string[] = [];
	const target = resolveNativeTarget(opts.platform, opts.arch, opts.libc);
	if (target.supported) {
		const prebuilds = resolve(opts.moduleDir, "../prebuilds");
		paths.push(resolve(prebuilds, `webtransport-native.${target.target}.node`));
	}
	const inWorkspace = isWorkspaceLayout(opts.moduleDir, opts.exists);
	if (inWorkspace) {
		const dev = devAddonDir(opts.moduleDir);
		for (const name of legacyDevBinaries(opts.platform, opts.arch)) {
			paths.push(resolve(dev, name));
		}
	}
	return { paths, overridden: false, inWorkspace };
}

export function devAddonDir(moduleDir: string): string {
	return resolve(moduleDir, "../../../crates/native");
}

export function moduleDirOf(moduleFile: string): string {
	return dirname(moduleFile);
}

export type AddonCopyRegistry = { path?: string };

/**
 * Two copies of the addon from different files crash the process on load
 * (each brings its own allocator), so once one copy is loaded any other path
 * is refused with an error that names both. The same file loads again freely:
 * the runtime's module cache returns the instance already loaded.
 */
export function singleAddonCopy(
	requireFn: (id: string) => unknown,
	registry: AddonCopyRegistry,
	realpath: (path: string) => string,
): (id: string) => unknown {
	return (request) => {
		const path = realpath(request);
		if (registry.path !== undefined && registry.path !== path) {
			throw new Error(
				`another copy of the native addon is already loaded in this process from ${registry.path}; ` +
					`loading a second copy from ${path} would crash the process. ` +
					`Import the package from one location, or set ${NATIVE_ADDON_OVERRIDE_ENV} to ${registry.path}`,
			);
		}
		const addon = requireFn(request);
		registry.path = path;
		return addon;
	};
}
