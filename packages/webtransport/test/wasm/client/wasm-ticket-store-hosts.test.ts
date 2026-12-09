import { afterEach, describe, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import {
	mkdirSync,
	mkdtempSync,
	readdirSync,
	rmSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	FileTicketStoreHost,
	IndexedDBTicketStoreHost,
} from "../../../src/wasm/client/ticket-store-hosts.js";

const BOUND_MS = 1000;

/** Fails the test (instead of hanging CI) when `p` does not settle in time. */
async function settle<T>(
	p: Promise<T>,
): Promise<{ ok: true; value: T } | { ok: false; error: unknown }> {
	return Promise.race([
		p.then(
			(value) => ({ ok: true as const, value }),
			(error: unknown) => ({ ok: false as const, error }),
		),
		Bun.sleep(BOUND_MS).then((): never => {
			throw new Error("operation still pending");
		}),
	]);
}

type Behavior = "commit" | "abort";

/** Scriptable IndexedDB: open outcomes and per-transaction outcomes. */
function installScriptedIndexedDB(script: {
	opens: Array<"fail" | "blocked" | "ok">;
	tx: Behavior;
}) {
	const data = new Map<string, Uint8Array>();
	const state = { openCalls: 0, closed: 0 };
	const db = {
		objectStoreNames: { contains: () => true },
		createObjectStore() {},
		onversionchange: null as (() => void) | null,
		close() {
			state.closed++;
		},
		transaction() {
			const tx = {
				error: null as Error | null,
				oncomplete: null as (() => void) | null,
				onerror: null as (() => void) | null,
				onabort: null as (() => void) | null,
				objectStore() {
					return {
						get(key: string) {
							const req = {
								result: undefined as Uint8Array | undefined,
								error: null as Error | null,
								onsuccess: null as (() => void) | null,
								onerror: null as (() => void) | null,
							};
							if (script.tx === "commit") {
								queueMicrotask(() => {
									req.result = data.get(key);
									req.onsuccess?.();
								});
							}
							return req;
						},
						put(value: Uint8Array, key: string) {
							if (script.tx === "commit") data.set(key, value);
						},
						delete(key: string) {
							if (script.tx === "commit")
								queueMicrotask(() => data.delete(key));
						},
					};
				},
			};
			setTimeout(() => {
				if (script.tx === "abort") {
					tx.error = new Error("QuotaExceededError");
					tx.onabort?.();
				} else {
					tx.oncomplete?.();
				}
			}, 5);
			return tx;
		},
	};
	(globalThis as { indexedDB?: unknown }).indexedDB = {
		open() {
			const outcome = script.opens[state.openCalls++] ?? "ok";
			const req = {
				result: db,
				error: null as Error | null,
				onsuccess: null as (() => void) | null,
				onerror: null as (() => void) | null,
				onblocked: null as (() => void) | null,
				onupgradeneeded: null as (() => void) | null,
			};
			queueMicrotask(() => {
				if (outcome === "fail") {
					req.error = new Error("open failed");
					req.onerror?.();
				} else if (outcome === "blocked") {
					req.onblocked?.();
				} else {
					req.onsuccess?.();
				}
			});
			return req;
		},
	};
	return { data, state, db };
}

afterEach(() => {
	delete (globalThis as { indexedDB?: unknown }).indexedDB;
});

describe("IndexedDBTicketStoreHost", () => {
	test("a failed open is not cached: the next call retries", async () => {
		const { state } = installScriptedIndexedDB({
			opens: ["fail", "ok"],
			tx: "commit",
		});
		const host = new IndexedDBTicketStoreHost("t-open-retry");
		const first = await settle(host.get("k"));
		expect(first.ok).toBe(false);
		const second = await settle(host.get("k"));
		expect(second.ok).toBe(true);
		expect(state.openCalls).toBe(2);
	});

	test("an aborted transaction rejects put/get/take instead of hanging", async () => {
		installScriptedIndexedDB({ opens: ["ok"], tx: "abort" });
		const host = new IndexedDBTicketStoreHost("t-abort");
		for (const op of <Array<() => Promise<unknown>>>[
			() => host.put("k", new Uint8Array([1])),
			() => host.get("k"),
			() => host.take("k"),
		]) {
			const r = await settle(op());
			expect(r.ok).toBe(false);
		}
	});

	test("onblocked rejects the open and a later call retries", async () => {
		const { state } = installScriptedIndexedDB({
			opens: ["blocked", "ok"],
			tx: "commit",
		});
		const host = new IndexedDBTicketStoreHost("t-blocked");
		expect((await settle(host.get("k"))).ok).toBe(false);
		expect((await settle(host.get("k"))).ok).toBe(true);
		expect(state.openCalls).toBe(2);
	});

	test("onversionchange closes the connection and the next call reopens", async () => {
		const { state, db } = installScriptedIndexedDB({
			opens: ["ok", "ok"],
			tx: "commit",
		});
		const host = new IndexedDBTicketStoreHost("t-versionchange");
		expect((await settle(host.get("k"))).ok).toBe(true);
		db.onversionchange?.();
		expect(state.closed).toBe(1);
		expect((await settle(host.get("k"))).ok).toBe(true);
		expect(state.openCalls).toBe(2);
	});

	test("round-trips a ticket and take() is single-use", async () => {
		installScriptedIndexedDB({ opens: ["ok"], tx: "commit" });
		const host = new IndexedDBTicketStoreHost("t-roundtrip");
		const ticket = new Uint8Array([1, 2, 3]);
		const put = await settle(host.put("k", ticket));
		expect(put.ok).toBe(true);
		const got = await settle(host.get("k"));
		expect(got.ok && got.value && Array.from(got.value)).toEqual([1, 2, 3]);
		const taken = await settle(host.take("k"));
		expect(taken.ok && taken.value && Array.from(taken.value)).toEqual([
			1, 2, 3,
		]);
		const again = await settle(host.take("k"));
		expect(again.ok && again.value).toBe(null);
	});
});

describe("FileTicketStoreHost", () => {
	const dirs: string[] = [];
	function tempDir(): string {
		const d = mkdtempSync(join(tmpdir(), "wt-ticket-host-"));
		dirs.push(d);
		return d;
	}
	afterEach(() => {
		for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
	});

	test("happy path: put, get, single-use take", async () => {
		const host = new FileTicketStoreHost(join(tempDir(), "tickets"));
		await host.put("a", new Uint8Array([9, 8]));
		expect(Array.from((await host.get("a")) ?? [])).toEqual([9, 8]);
		expect(Array.from((await host.take("a")) ?? [])).toEqual([9, 8]);
		expect(await host.take("a")).toBe(null);
		expect(await host.get("a")).toBe(null);
	});

	test.skipIf(process.platform === "win32")(
		"directory is 0700 and ticket files are 0600",
		async () => {
			const dir = join(tempDir(), "tickets");
			const host = new FileTicketStoreHost(dir);
			await host.put("a", new Uint8Array([1]));
			expect(statSync(dir).mode & 0o777).toBe(0o700);
			const files = readdirSync(dir);
			expect(files.length).toBe(1);
			expect(statSync(join(dir, files[0] as string)).mode & 0o777).toBe(0o600);
		},
	);

	test.skipIf(process.platform === "win32")(
		"take: a cleanup failure does not replace the original read error",
		async () => {
			const dir = join(tempDir(), "tickets");
			const host = new FileTicketStoreHost(dir);
			await host.put("a", new Uint8Array([1]));
			// Corrupt the claimed file's type: make the ticket a directory so the
			// read fails (non-regular) AND unlink of the claim fails (EISDIR/EPERM).
			const file = join(dir, readdirSync(dir)[0] as string);
			rmSync(file);
			mkdirSync(file);
			writeFileSync(join(file, "inner"), "x");
			const r = await settle(host.take("a"));
			expect(r.ok).toBe(false);
			if (!r.ok) {
				expect(String((r.error as Error).message)).toMatch(
					/non-regular|Refusing/,
				);
			}
		},
	);

	test.skipIf(process.platform === "win32")(
		"put: a cleanup failure does not replace the original rename error",
		async () => {
			const dir = join(tempDir(), "tickets");
			const host = new FileTicketStoreHost(dir);
			const rename = spyOn(fs, "renameSync").mockImplementation(() => {
				throw Object.assign(new Error("rename failed"), { code: "EXDEV" });
			});
			const unlink = spyOn(fs, "unlinkSync").mockImplementation(() => {
				throw Object.assign(new Error("unlink failed"), { code: "EPERM" });
			});
			try {
				const r = await settle(host.put("a", new Uint8Array([1])));
				expect(r.ok).toBe(false);
				if (!r.ok) expect((r.error as Error).message).toBe("rename failed");
			} finally {
				rename.mockRestore();
				unlink.mockRestore();
			}
		},
	);
});
