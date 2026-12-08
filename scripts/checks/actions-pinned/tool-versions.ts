import { TOOLCHAIN_PATH } from "./paths.ts";
import { approvedVersions, EXACT_SEMVER, TOOLCHAIN } from "./toolchain.ts";
import { scalar } from "./workflow-files.ts";

export function exactVersionViolation(
	key: string,
	value: string,
	lines: string[],
): string | undefined {
	const normalized = scalar(value);
	const matrixReference = /^\$\{\{\s*matrix\.([A-Za-z0-9_-]+)\s*\}\}$/.exec(
		normalized,
	)?.[1];
	if (matrixReference) {
		const escaped = matrixReference.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
		const matrixValues = lines
			.map(
				(line) =>
					new RegExp(`^\\s+${escaped}:\\s*\\[(.+)\\]\\s*(?:#.*)?$`).exec(
						line,
					)?.[1],
			)
			.find(Boolean);
		if (matrixValues) {
			const values = matrixValues.split(",").map(scalar);
			const approved = approvedVersions(key);
			if (
				values.length > 0 &&
				values.every(
					(candidate) =>
						EXACT_SEMVER.test(candidate) && approved.includes(candidate),
				)
			) {
				return undefined;
			}
		}
		const includeValues = lines
			.map(
				(line) =>
					new RegExp(`^\\s+${escaped}:\\s*(.+?)\\s*(?:#.*)?$`).exec(line)?.[1],
			)
			.map((candidate) => (candidate ? scalar(candidate) : undefined))
			.filter(
				(candidate): candidate is string =>
					typeof candidate === "string" && EXACT_SEMVER.test(candidate),
			);
		const approved = approvedVersions(key);
		if (
			includeValues.length > 0 &&
			includeValues.every((candidate) => approved.includes(candidate))
		) {
			return undefined;
		}
		return `${key} matrix ${matrixReference} must contain only exact three-part versions`;
	}
	if (!EXACT_SEMVER.test(normalized)) {
		return `${key} must be an exact three-part version, not ${JSON.stringify(normalized)}`;
	}
	const approved = approvedVersions(key);
	if (!approved.includes(normalized)) {
		return `${key} ${normalized} is not listed in ${TOOLCHAIN_PATH}`;
	}
	return undefined;
}

export function commandVersionViolation(line: string): string | undefined {
	const cargoInstall =
		/\bcargo install (cargo-audit|wasm-bindgen-cli|cargo-llvm-cov|cargo-fuzz)\b[^\n]*--version\s+(\d+\.\d+\.\d+)\b/.exec(
			line,
		);
	if (cargoInstall?.[1] && cargoInstall[2]) {
		const approved = {
			"cargo-audit": TOOLCHAIN.cargoAudit,
			"wasm-bindgen-cli": TOOLCHAIN.wasmBindgen,
			"cargo-llvm-cov": TOOLCHAIN.cargoLlvmCov,
			"cargo-fuzz": TOOLCHAIN.cargoFuzz,
		}[cargoInstall[1]];
		if (!approved) return `unsupported release tool ${cargoInstall[1]}`;
		if (!approved.includes(cargoInstall[2])) {
			return `${cargoInstall[1]} ${cargoInstall[2]} is not listed in ${TOOLCHAIN_PATH}`;
		}
	}
	const npmInstall =
		/\bnpm\s+install\s+(?:--global|-g)\s+npm@(\d+\.\d+\.\d+)\b/.exec(line)?.[1];
	if (npmInstall && !TOOLCHAIN.npm.includes(npmInstall)) {
		return `npm ${npmInstall} is not listed in ${TOOLCHAIN_PATH}`;
	}
	const playwright = /\b(?:bunx|npx)\s+playwright@(\d+\.\d+\.\d+)\b/.exec(
		line,
	)?.[1];
	if (playwright && !TOOLCHAIN.playwright.includes(playwright)) {
		return `Playwright ${playwright} is not listed in ${TOOLCHAIN_PATH}`;
	}
	const napiRsCli = /@napi-rs\/cli@(\d+\.\d+\.\d+)\b/.exec(line)?.[1];
	if (napiRsCli && !TOOLCHAIN.napiRsCli.includes(napiRsCli)) {
		return `@napi-rs/cli ${napiRsCli} is not listed in ${TOOLCHAIN_PATH}`;
	}
	return undefined;
}

export function iwaPackagingToolsViolation(line: string): string | undefined {
	const install = /\bnpm\s+(?:i|install)\s+(.+)$/.exec(line);
	if (!install?.[1]) return undefined;
	const requested = install[1].trim().split(/\s+/);
	const required: Array<[string, string[]]> = [
		["wbn", TOOLCHAIN.wbn],
		["wbn-sign", TOOLCHAIN.wbnSign],
		["playwright", TOOLCHAIN.playwright],
	];
	const relevant = required.filter(([name]) =>
		requested.some((value) => value === name || value.startsWith(`${name}@`)),
	);
	if (relevant.length === 0) return undefined;
	for (const [name, approved] of relevant) {
		const token = requested.find(
			(value) => value === name || value.startsWith(`${name}@`),
		);
		const version = token?.slice(name.length + 1);
		if (
			!version ||
			!EXACT_SEMVER.test(version) ||
			!approved.includes(version)
		) {
			return "IWA packaging tools must use exact allowlisted versions";
		}
	}
	return undefined;
}
