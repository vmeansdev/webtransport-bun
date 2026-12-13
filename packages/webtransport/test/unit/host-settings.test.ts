import fs from "node:fs";
import { expect, spyOn, test } from "bun:test";
import { wasmPoolKey } from "../../src/wasm/client/wasm-endpoint-pool.js";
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

test("endpoint reuse requires identical ticket store ownership", () => {
	const input = {
		scheme: "https",
		host: "localhost",
		port: 443,
		tlsFingerprint: "pinned",
	};
	const store = {};
	const key = wasmPoolKey({ ...input, ticketStore: store });
	expect(wasmPoolKey({ ...input, ticketStore: store })).toBe(key);
	expect(wasmPoolKey({ ...input, ticketStore: {} })).not.toBe(key);
	expect(wasmPoolKey(input)).not.toBe(key);
	expect(wasmPoolKey({ ...input, ticketStore: null })).toBe(wasmPoolKey(input));
});

test.skipIf(process.platform === "win32")(
	"ticket replacement between inspection and open cannot redirect a read",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-switch-"));
		try {
			const host = new FileTicketStoreHost(root);
			await host.put("a", Uint8Array.of(7));
			const file = join(root, readdirSync(root)[0]!);
			const target = join(root, "target");
			writeFileSync(target, "unchanged");
			for (const replacement of ["missing", "directory", "symlink", "io"]) {
				writeFileSync(file, "before");
				let intercepted = false;
				const original = fs.statSync(file);
				const isFile = fs.Stats.prototype.isFile;
				// Replace only this inode after lstat classified it, before O_NOFOLLOW.
				const hook = spyOn(fs.Stats.prototype, "isFile").mockImplementation(
					function (this: fs.Stats) {
						const regular = isFile.call(this);
						if (this.dev !== original.dev || this.ino !== original.ino)
							return regular;
						if (intercepted && replacement === "io")
							throw Object.assign(Error("fixture read error"), { code: "EIO" });
						if (!intercepted) {
							intercepted = true;
							if (replacement !== "io") rmSync(file);
							if (replacement === "directory") mkdirSync(file);
							if (replacement === "symlink") symlinkSync(target, file);
						}
						return regular;
					},
				);
				try {
					const read = host.get("a");
					if (replacement === "missing") expect(await read).toBeNull();
					else if (replacement === "directory")
						await expect(read).rejects.toThrow("non-regular");
					else if (replacement === "symlink")
						await expect(read).rejects.toThrow("symlink");
					else await expect(read).rejects.toMatchObject({ code: "EIO" });
					expect(intercepted).toBe(true);
				} finally {
					hook.mockRestore();
					rmSync(file, { recursive: true, force: true });
				}
			}
			expect(readFileSync(target, "utf8")).toBe("unchanged");
		} finally {
			rmSync(root, { recursive: true, force: true });
		}
	},
);

test("server forwards explicit QPACK settings, including zero and false", () => {
	for (const options of [
		{},
		{ qpackMaxTableCapacity: 0 },
		{ qpackMaxTableCapacity: 4096 },
		{ enableDynamicQpack: false },
		{ enableDynamicQpack: true },
	]) {
		const config = buildServerConfig({
			port: 0,
			onSession() {},
			tls: { certPem: "fixture", keyPem: "fixture" },
			...options,
		});
		const wire = JSON.parse(config.serverOptsJson);
		for (const key of [
			"qpackMaxTableCapacity",
			"enableDynamicQpack",
		] as const) {
			expect(Object.hasOwn(wire, key)).toBe(Object.hasOwn(options, key));
			if (Object.hasOwn(options, key)) expect(wire[key]).toBe(options[key]);
		}
	}
});
