import { readdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { assertChecksums, sha256 } from "./checksums.ts";
import { wasmDistDir } from "./config.ts";

export async function walkFiles(dir: string, prefix = ""): Promise<string[]> {
	const result: string[] = [];
	for (const entry of await readdir(dir, { withFileTypes: true })) {
		const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
		if (entry.isDirectory())
			result.push(...(await walkFiles(path.join(dir, entry.name), relative)));
		else if (entry.isFile()) result.push(relative);
	}
	return result.sort();
}

export async function finalizeProductionWasm(): Promise<void> {
	// wasm-bindgen's `nodejs` target is CommonJS. Scope that generated glue away
	// from the published package's root `type: module` so `/wasm` can import it.
	await writeFile(
		path.join(wasmDistDir, "node", "package.json"),
		'{"private":true,"type":"commonjs"}\n',
		"utf8",
	);
	const marker = {
		schemaVersion: 1,
		profile: "release",
		devInsecure: false,
		targets: ["nodejs", "web"],
		// WtEvent wire v4: session_id on session-scoped events, SessionClosed
		// tag 9 carrying the close reason, SessionDraining tag 10,
		// StreamFinished tag 11.
		eventWireVersion: 4,
	};
	await writeFile(
		path.join(wasmDistDir, "PRODUCTION_BUILD.json"),
		`${JSON.stringify(marker, null, 2)}\n`,
		"utf8",
	);
	const wasmFiles = (await walkFiles(wasmDistDir)).filter(
		(file) => file !== "SHA256SUMS" && file !== "PRODUCTION_BUILD.json",
	);
	const checksumLines: string[] = [];
	for (const file of wasmFiles) {
		checksumLines.push(
			`${await sha256(path.join(wasmDistDir, file))}  ${file}`,
		);
	}
	await writeFile(
		path.join(wasmDistDir, "SHA256SUMS"),
		`${checksumLines.join("\n")}\n`,
		"utf8",
	);
}

export async function assertProductionWasm(): Promise<void> {
	const marker = JSON.parse(
		await readFile(path.join(wasmDistDir, "PRODUCTION_BUILD.json"), "utf8"),
	) as Record<string, unknown>;
	if (marker.profile !== "release" || marker.devInsecure !== false) {
		throw new Error("WASM production provenance marker is invalid");
	}
	if (marker.eventWireVersion !== 4) {
		throw new Error(
			`WASM eventWireVersion mismatch: expected 4, got ${String(marker.eventWireVersion)}`,
		);
	}
	const nodePackage = JSON.parse(
		await readFile(path.join(wasmDistDir, "node", "package.json"), "utf8"),
	) as Record<string, unknown>;
	if (nodePackage.type !== "commonjs") {
		throw new Error("Node WASM glue is not scoped as CommonJS");
	}
	const wasmFiles = (await walkFiles(wasmDistDir)).filter(
		(file) => file !== "SHA256SUMS" && file !== "PRODUCTION_BUILD.json",
	);
	await assertChecksums(wasmDistDir, wasmFiles);
	const nodeWasm = path.join(wasmDistDir, "node", "webtransport_wasm_bg.wasm");
	const webWasm = path.join(wasmDistDir, "web", "webtransport_wasm_bg.wasm");
	// Provenance signal: PRODUCTION_BUILD.json (devInsecure: false), not a
	// brittle binary string search for compiled-out error text.
	if ((await sha256(nodeWasm)) !== (await sha256(webWasm))) {
		throw new Error(
			"node and web wrappers do not contain the same production WASM binary",
		);
	}
}
