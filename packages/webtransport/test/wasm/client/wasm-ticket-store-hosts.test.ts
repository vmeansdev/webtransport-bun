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
import { MemoryTicketStoreHost } from "../../../src/wasm/endpoint/endpoint-types.js";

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

type Behavior = "commit" | "abort" | "error" | "throw";

/** Scriptable IndexedDB: open outcomes and per-transaction outcomes. */
function installScriptedIndexedDB(script: {
	opens: Array<"fail" | "blocked" | "ok">;
	tx: Behavior;
	available?: boolean;
}) {
	const data = new Map<string, Uint8Array>();
	const state = {
		openCalls: 0,
		closed: 0,
		abandonedCloses: 0,
		abandonedTransactions: 0,
		created: [] as string[],
	};
	const failure = new Error("transaction rejected");
	let completeBlocked: () => void = () => {
		throw new Error("no blocked request");
	};
	const db = {
		objectStoreNames: { contains: () => script.available ?? true },
		createObjectStore(name: string) {
			state.created.push(name);
		},
		onversionchange: null as (() => void) | null,
		close() {
			state.closed++;
		},
		transaction() {
			if (script.tx === "throw") throw failure;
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
					tx.error = failure;
					tx.onabort?.();
				} else if (script.tx === "error") {
					tx.error = failure;
					tx.onerror?.();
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
					req.result = {
						...db,
						close() {
							state.abandonedCloses++;
						},
						transaction() {
							state.abandonedTransactions++;
							return db.transaction();
						},
					};
					completeBlocked = () => req.onsuccess?.();
					req.onblocked?.();
				} else {
					if (script.available !== undefined) req.onupgradeneeded?.();
					req.onsuccess?.();
				}
			});
			return req;
		},
	};
	return { data, state, db, failure, completeBlocked: () => completeBlocked() };
}

const original = Object.getOwnPropertyDescriptor(globalThis, "indexedDB");
afterEach(() => {
	if (original) Object.defineProperty(globalThis, "indexedDB", original);
	else delete (globalThis as { indexedDB?: unknown }).indexedDB;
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
		if (!first.ok) expect((first.error as Error).message).toBe("open failed");
		const second = await settle(host.get("k"));
		expect(second).toEqual({ ok: true, value: null });
		expect(state.openCalls).toBe(2);
	});

	test("transaction errors, aborts and synchronous failures preserve the cause", async () => {
		for (const tx of ["abort", "error", "throw"] as const) {
			const { failure } = installScriptedIndexedDB({ opens: ["ok"], tx });
			const host = new IndexedDBTicketStoreHost();
			for (const op of [
				() => host.put("k", new Uint8Array([1])),
				() => host.get("k"),
				() => host.take("k"),
			]) {
				const result = await settle<unknown>(op());
				expect(result.ok).toBe(false);
				if (!result.ok) expect(result.error).toBe(failure);
			}
		}
	});

	test("a late success after blocked closes only the abandoned connection", async () => {
		const { state, completeBlocked, data } = installScriptedIndexedDB({
			opens: ["blocked", "ok"],
			tx: "commit",
		});
		data.set("k", Uint8Array.of(7));
		const host = new IndexedDBTicketStoreHost();
		const first = await settle(host.get("k"));
		expect(first.ok).toBe(false);
		if (!first.ok)
			expect((first.error as Error).message).toBe("indexedDB open blocked");
		const retry = host.get("k");
		expect(state.openCalls).toBe(2);
		completeBlocked();
		expect(state.abandonedCloses).toBe(1);
		expect(await settle(retry)).toEqual({ ok: true, value: Uint8Array.of(7) });
		expect(await settle(host.get("k"))).toEqual({
			ok: true,
			value: Uint8Array.of(7),
		});
		expect(state).toEqual({
			openCalls: 2,
			closed: 0,
			abandonedCloses: 1,
			abandonedTransactions: 0,
			created: [],
		});
	});

	test("upgrade creates only missing stores and take evicts corrupt rows", async () => {
		for (const available of [false, true]) {
			const { data, state } = installScriptedIndexedDB({
				opens: ["ok"],
				tx: "commit",
				available,
			});
			const host = new IndexedDBTicketStoreHost("tickets", "authority");
			data.set("key", "legacy" as unknown as Uint8Array);
			expect(await settle(host.take("key"))).toEqual({ ok: true, value: null });
			expect(data.has("key")).toBe(false);
			expect(state.created).toEqual(available ? [] : ["authority"]);
		}
	});

	test("missing IndexedDB rejects without caching an unavailable factory", async () => {
		delete (globalThis as { indexedDB?: unknown }).indexedDB;
		const host = new IndexedDBTicketStoreHost();
		const absent = await settle(host.get("k"));
		expect(absent.ok).toBe(false);
		if (!absent.ok)
			expect((absent.error as Error).message).toBe(
				"indexedDB is not available",
			);
		installScriptedIndexedDB({ opens: ["ok"], tx: "commit" });
		expect(await settle(host.get("k"))).toEqual({ ok: true, value: null });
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
		"put preserves the rename error through cleanup and failed take claims own no file",
		async () => {
			const dir = join(tempDir(), "tickets");
			const host = new FileTicketStoreHost(dir);
			const originalError = Object.assign(new Error("rename failed"), {
				code: "EXDEV",
			});
			const rename = spyOn(fs, "renameSync").mockImplementation(() => {
				throw originalError;
			});
			const unlink = spyOn(fs, "unlinkSync").mockImplementation(() => {
				throw Object.assign(new Error("unlink failed"), { code: "EPERM" });
			});
			try {
				const r = await settle(host.put("a", new Uint8Array([1])));
				expect(r.ok).toBe(false);
				if (!r.ok) expect(r.error).toBe(originalError);
				expect(rename).toHaveBeenCalledTimes(1);
				expect(unlink).toHaveBeenCalledTimes(1);
				expect(unlink.mock.calls[0]?.[0]).toBe(rename.mock.calls[0]?.[0]);
				const take = await settle(host.take("a"));
				expect(take.ok).toBe(false);
				if (!take.ok) expect(take.error).toBe(originalError);
				expect(rename).toHaveBeenCalledTimes(2);
				expect(unlink).toHaveBeenCalledTimes(1);
			} finally {
				rename.mockRestore();
				unlink.mockRestore();
			}
		},
	);
});
for (const backend of ["memory", "indexedDB"] as const) {
	for (const type of ["Buffer", "Uint8Array"] as const) {
		test(`${backend} snapshots offset ${type} tickets before opening storage`, async () => {
			if (backend === "indexedDB")
				installScriptedIndexedDB({ opens: ["ok"], tx: "commit" });
			const host =
				backend === "indexedDB"
					? new IndexedDBTicketStoreHost()
					: new MemoryTicketStoreHost();
			const bytes = [99, 1, 2, 98];
			const input = (
				type === "Buffer" ? Buffer.from(bytes) : Uint8Array.from(bytes)
			).subarray(1, 3);
			const write = host.put("origin", input);
			input[0] = 77;
			expect(await settle(write)).toEqual({ ok: true, value: undefined });
			input[1] = 66;
			const read = await settle(host.get("origin"));
			if (!read.ok || !read.value) throw new Error("stored ticket missing");
			expect([...read.value]).toEqual([1, 2]);
			read.value[1] = 88;
			expect(input[1]).toBe(66);
			const taken = await settle(host.take("origin"));
			if (!taken.ok || !taken.value)
				throw new Error("ticket missing on first take");
			expect([...taken.value]).toEqual([1, 2]);
			expect(await settle(host.take("origin"))).toEqual({
				ok: true,
				value: null,
			});
		});
	}
}
