import { npmCacheDir } from "./config.ts";

export function sharedEnv(): NodeJS.ProcessEnv {
	const env = { ...process.env };
	for (const name of Object.keys(env))
		if (name.toUpperCase() === "WEBTRANSPORT_NATIVE_ADDON_PATH")
			delete env[name];
	return {
		...env,
		NPM_CONFIG_CACHE: npmCacheDir,
		WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
		WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS: "1",
		DENO_NO_UPDATE_CHECK: "1",
	};
}

export function envInteger(name: string, fallback: number): number {
	const raw = process.env[name];
	if (raw === undefined) return fallback;
	const parsed = Number(raw);
	if (!/^[1-9]\d*$/.test(raw) || parsed > 2147483647) {
		throw new Error(`${name} must be a positive integer in 1..2147483647`);
	}
	return parsed;
}

export { formatCapturedOutput } from "../../process-tree.ts";
