import { npmCacheDir } from "./config.ts";

export function sharedEnv(): NodeJS.ProcessEnv {
	return {
		...process.env,
		NPM_CONFIG_CACHE: npmCacheDir,
		WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
		WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS: "1",
		DENO_NO_UPDATE_CHECK: "1",
	};
}

export function envInteger(name: string, fallback: number): number {
	const raw = process.env[name];
	if (raw === undefined) return fallback;
	const parsed = Number.parseInt(raw, 10);
	if (!Number.isFinite(parsed) || parsed <= 0) {
		throw new Error(`${name} must be a positive integer`);
	}
	return parsed;
}

export function formatCapturedOutput(stdout: string, stderr: string): string {
	const sections: string[] = [];
	if (stdout.length > 0) sections.push(`stdout:\n${stdout}`);
	if (stderr.length > 0) sections.push(`stderr:\n${stderr}`);
	return sections.length > 0 ? `\n${sections.join("\n")}` : "";
}
