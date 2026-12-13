import { expect, test } from "bun:test";
import {
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildServerConfig } from "../../src/native/server/server-config.js";
import { FileTicketStoreHost } from "../../src/wasm/client/ticket-store-hosts.js";

test("server passes only specified pacer fields across the native boundary", () => {
	for (const egressPacer of [
		{ pps: 1 },
		{ pps: 1000000, clump: 64, queueMs: 5000 },
		{ pps: 2000, clump: 1 },
		{ pps: 5000, queueMs: 1 },
	]) {
		const config = buildServerConfig({
			port: 0,
			onSession() {},
			tls: { certPem: "fixture", keyPem: "fixture" },
			egressPacer,
		});
		expect(JSON.parse(config.serverOptsJson).egressPacer).toStrictEqual(
			egressPacer,
		);
	}
});

test("ticket reads distinguish missing keys and non-regular files", async () => {
	const root = mkdtempSync(join(tmpdir(), "wt-case-"));
	try {
		const host = new FileTicketStoreHost(root);
		expect(await host.get("a")).toBeNull();
		await host.put("a", Uint8Array.of(7));
		const files = readdirSync(root);
		expect(files).toHaveLength(1);
		if (!files[0]) throw Error("missing ticket file");
		const file = join(root, files[0]);
		rmSync(file);
		mkdirSync(file);
		await expect(host.get("a")).rejects.toThrow(/non-regular|EISDIR|EPERM/);
		await expect(host.put("a", Uint8Array.of(3))).rejects.toThrow(
			/non-regular/,
		);
		if (process.platform === "win32") return;
		rmSync(file, { recursive: true });
		const target = join(root, "target");
		writeFileSync(target, "unchanged");
		symlinkSync(target, file);
		await expect(host.get("a")).rejects.toThrow(/symlink/);
		await expect(host.put("a", Uint8Array.of(9))).rejects.toThrow(/symlink/);
		await expect(host.take("a")).rejects.toThrow(/symlink/);
		expect(readFileSync(target, "utf8")).toBe("unchanged");
		expect(readdirSync(root)).toEqual(["target"]);
		symlinkSync(root, `${file}-link`);
		expect(() => new FileTicketStoreHost(`${file}-link`)).toThrow(
			/unsafe ticket directory/,
		);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});
