import { readFileSync } from "node:fs";
import path from "node:path";
import { runPackageCommand } from "./command.ts";
import { type PackResult, packageDir } from "./config.ts";

export function parsePackResult(output: string): PackResult {
	const parsed = JSON.parse(output) as PackResult[];
	if (!parsed[0]?.files)
		throw new Error("npm pack did not return a file manifest");
	return parsed[0];
}

export async function packResult(dryRun: boolean): Promise<PackResult> {
	const args = ["pack"];
	if (dryRun) args.push("--dry-run");
	args.push("--json", "--ignore-scripts");
	return parsePackResult(
		await runPackageCommand("npm", args, {
			cwd: packageDir,
			label: "npm pack",
		}),
	);
}

export function normalizedPackFiles(result: PackResult): string[] {
	return (result.files ?? [])
		.map((file) => file.path.replaceAll("\\", "/"))
		.sort();
}

export function packageManifestExports(): unknown {
	return (
		JSON.parse(readFileSync(path.join(packageDir, "package.json"), "utf8")) as {
			exports?: unknown;
		}
	).exports;
}

/** Every `exports` target as `[subpath, file]`, across all conditions. */
export function exportTargets(exportsMap: unknown): Array<[string, string]> {
	const targets: Array<[string, string]> = [];
	const walk = (subpath: string, value: unknown): void => {
		if (typeof value === "string") {
			targets.push([subpath, value.replace(/^\.\//, "")]);
		} else if (value && typeof value === "object") {
			for (const nested of Object.values(value)) walk(subpath, nested);
		}
	};
	if (exportsMap && typeof exportsMap === "object") {
		for (const [subpath, value] of Object.entries(exportsMap)) {
			walk(subpath, value);
		}
	}
	return targets;
}

export function assertPackageManifest(
	result: PackResult,
	manifestExports: unknown = packageManifestExports(),
): string[] {
	const files = normalizedPackFiles(result);
	const fileSet = new Set(files);
	const required = [
		"package.json",
		"README.md",
		"LICENSE",
		"dist/index.js",
		"dist/index.d.ts",
		"dist/wasm.js",
		"dist/wasm.d.ts",
		"wasm-dist/PRODUCTION_BUILD.json",
		"wasm-dist/SHA256SUMS",
		"wasm-dist/node/package.json",
		"wasm-dist/node/webtransport_wasm.js",
		"wasm-dist/node/webtransport_wasm.d.ts",
		"wasm-dist/node/webtransport_wasm_bg.wasm",
		"wasm-dist/web/webtransport_wasm.js",
		"wasm-dist/web/webtransport_wasm.d.ts",
		"wasm-dist/web/webtransport_wasm_bg.wasm",
	];
	const missing = required.filter((file) => !fileSet.has(file));
	const targets = exportTargets(manifestExports);
	if (targets.length === 0) {
		missing.push("package.json exports map (empty or unreadable)");
	}
	for (const [subpath, file] of targets) {
		if (!fileSet.has(file)) missing.push(`${file} (exports "${subpath}")`);
	}
	const currentLane = new RegExp(
		`^prebuilds/webtransport-native\\.${process.platform}-${process.arch}(?:-(?:msvc|gnu|musl))?\\.node$`,
	);
	if (!files.some((file) => currentLane.test(file))) {
		missing.push(
			`prebuilds/webtransport-native.${process.platform}-${process.arch}[variant].node`,
		);
	}
	if (!fileSet.has("prebuilds/SHA256SUMS")) {
		missing.push("prebuilds/SHA256SUMS");
	}
	if (missing.length > 0) {
		throw new Error(`package manifest is missing:\n- ${missing.join("\n- ")}`);
	}

	const forbidden = files.filter(
		(file) =>
			/(^|\/)(?:node_modules|target|test|tests|certs?|\.git)(?:\/|$)/i.test(
				file,
			) ||
			/(?:^|\/)(?:\.env(?:\..+)?|\.npmrc|(?:cert|key)\.pem|.+\.key)$/i.test(
				file,
			) ||
			(/\.ts$/.test(file) && !/\.d\.ts$/.test(file)) ||
			/(?:^|\/)pkg(?:\/|$)/.test(file) ||
			/dev-insecure/i.test(file),
	);
	if (forbidden.length > 0) {
		throw new Error(
			`package manifest contains forbidden files:\n- ${forbidden.join("\n- ")}`,
		);
	}
	return files;
}
