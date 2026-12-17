import { afterEach, describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const tempRoots: string[] = [];

type InteropWaitHelpers = {
	createMonotonicDeadline: (timeoutMs: number) => {
		remainingMs: () => number;
		expired: () => boolean;
	};
	nextWithTimeout: <T>(
		iter: AsyncIterator<T>,
		timeoutMs: number,
		label: string,
		idleDeadline?: () => number,
	) => Promise<IteratorResult<T>>;
	fetchWithTimeout: (
		input: Parameters<typeof fetch>[0],
		init: Parameters<typeof fetch>[1],
		timeoutMs: number,
		label: string,
		idleDeadline?: { remainingMs: () => number; expired: () => boolean },
	) => Promise<Response>;
	readWithTimeout: (
		reader: {
			read: () => Promise<unknown>;
			cancel: (reason?: unknown) => PromiseLike<void>;
		},
		timeoutMs: number,
		label: string,
		idleDeadline?: () => number,
	) => Promise<unknown>;
	promiseWithTimeout: <T>(
		promise: PromiseLike<T>,
		timeoutMs: number,
		label: string,
		idleDeadline?: () => number,
	) => Promise<T>;
};

afterEach(() => {
	for (const root of tempRoots.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

function makeTempRoot(): string {
	const root = mkdtempSync(join(tmpdir(), "wt-bounded-waits-"));
	tempRoots.push(root);
	return root;
}

function writeFixture(
	root: string,
	relativePath: string,
	contents: string,
): void {
	const fullPath = join(root, relativePath);
	mkdirSync(dirname(fullPath), { recursive: true });
	writeFileSync(fullPath, contents, "utf8");
}

function runScanner(root: string) {
	return spawnSync(process.execPath, ["scripts/check-bounded-waits.ts"], {
		cwd: PROJECT_ROOT,
		env: {
			...process.env,
			CHECK_BOUNDED_WAITS_ROOT: root,
			CHECK_BOUNDED_WAITS_TARGETS: [
				"packages/webtransport/test",
				"tools/interop/tests",
				"tools/interop/tests-wasm",
				"tools/interop/browser-helpers.ts",
				"tools/interop/run-iwa.mjs",
				"examples/webtransport-wasm-iwa/app.js",
			].join(":"),
		},
		encoding: "utf8",
	});
}

function runDefaultScanner(root: string) {
	return spawnSync(process.execPath, ["scripts/check-bounded-waits.ts"], {
		cwd: PROJECT_ROOT,
		env: {
			...process.env,
			CHECK_BOUNDED_WAITS_ROOT: root,
			CHECK_BOUNDED_WAITS_TARGETS: undefined,
		},
		encoding: "utf8",
	});
}

async function interopWaitHelpers(): Promise<InteropWaitHelpers> {
	return (await import(
		"../../../../tools/interop/browser-helpers.ts"
	)) as unknown as InteropWaitHelpers;
}

function iteratorSettledByReturn(): AsyncIterator<Uint8Array> {
	let resolveNext: (result: IteratorResult<Uint8Array>) => void = () => {};
	const pendingNext = new Promise<IteratorResult<Uint8Array>>((resolve) => {
		resolveNext = resolve;
	});
	return {
		next: () => pendingNext,
		return: async () => {
			resolveNext({ done: true, value: undefined });
			return { done: true, value: undefined };
		},
	};
}

describe("bounded wait helpers", () => {
	it("package nextWithTimeout rejects when return settles the pending next", async () => {
		await expect(
			nextWithTimeout(
				iteratorSettledByReturn(),
				40,
				"package iterator cleanup race",
			),
		).rejects.toThrow("timeout after 40ms: package iterator cleanup race");
	});

	it("package readWithTimeout rejects when cancel settles a real stream read", async () => {
		let cancelled = false;
		const stream = new ReadableStream<Uint8Array>({
			cancel: () => {
				cancelled = true;
			},
		});
		const reader = stream.getReader();

		await expect(
			readWithTimeout(reader, 40, "package stream cleanup race"),
		).rejects.toThrow("timeout after 40ms: package stream cleanup race");
		expect(cancelled).toBe(true);
	});

	it("interop nextWithTimeout rejects when return settles the pending next", async () => {
		const helpers = await interopWaitHelpers();
		await expect(
			helpers.nextWithTimeout(
				iteratorSettledByReturn(),
				40,
				"interop iterator cleanup race",
			),
		).rejects.toThrow("timeout after 40ms: interop iterator cleanup race");
	});

	it("interop readWithTimeout rejects when cancel settles a real stream read", async () => {
		const helpers = await interopWaitHelpers();
		let cancelled = false;
		const stream = new ReadableStream<Uint8Array>({
			cancel: () => {
				cancelled = true;
			},
		});
		const reader = stream.getReader();

		await expect(
			helpers.readWithTimeout(reader, 40, "interop stream cleanup race"),
		).rejects.toThrow("timeout after 40ms: interop stream cleanup race");
		expect(cancelled).toBe(true);
	});

	it("interop promiseWithTimeout rejects a stalled browser lifecycle promise", async () => {
		const helpers = await interopWaitHelpers();
		await expect(
			helpers.promiseWithTimeout(
				new Promise<never>(() => {}),
				40,
				"interop lifecycle",
			),
		).rejects.toThrow("timeout after 40ms: interop lifecycle");
	});

	it("interop fetchWithTimeout aborts a stalled health fetch at the shared deadline", async () => {
		const helpers = await interopWaitHelpers();
		const originalFetch = globalThis.fetch;
		let seenSignal: AbortSignal | undefined;
		const startedAt = performance.now();

		globalThis.fetch = (async (
			_input: Parameters<typeof fetch>[0],
			init?: Parameters<typeof fetch>[1],
		) => {
			seenSignal = init?.signal ?? undefined;
			return await new Promise<Response>((_resolve, reject) => {
				seenSignal?.addEventListener(
					"abort",
					() => reject(seenSignal?.reason ?? new Error("aborted")),
					{ once: true },
				);
			});
		}) as typeof fetch;

		try {
			await expect(
				helpers.fetchWithTimeout(
					"http://127.0.0.1:4434/health",
					{ cache: "no-store" } as Parameters<typeof fetch>[1],
					500,
					"interop stalled fetch",
					helpers.createMonotonicDeadline(40),
				),
			).rejects.toThrow("timeout after 500ms: interop stalled fetch");
			expect(seenSignal?.aborted).toBe(true);
			expect(performance.now() - startedAt).toBeLessThan(180);
		} finally {
			globalThis.fetch = originalFetch;
		}
	});

	it("interop nextWithTimeout cancels a stalled iterator", async () => {
		const helpers = await interopWaitHelpers();

		let returnCalls = 0;
		const iter: AsyncIterator<Uint8Array> = {
			next: () => new Promise<IteratorResult<Uint8Array>>(() => {}),
			return: async () => {
				returnCalls += 1;
				return { done: true, value: undefined };
			},
		};

		await expect(
			helpers.nextWithTimeout(iter, 40, "interop iterator"),
		).rejects.toThrow("timeout after 40ms: interop iterator");
		expect(returnCalls).toBe(1);
	});

	it("interop nextWithTimeout honors an earlier shared idle deadline", async () => {
		const helpers = await interopWaitHelpers();

		const iter: AsyncIterator<Uint8Array> = {
			next: () => new Promise<IteratorResult<Uint8Array>>(() => {}),
			return: async () => ({ done: true, value: undefined }),
		};
		const startedAt = performance.now();

		await expect(
			helpers.nextWithTimeout(
				iter,
				500,
				"shared idle deadline",
				() => startedAt + 40,
			),
		).rejects.toThrow("timeout after 500ms: shared idle deadline");
		expect(performance.now() - startedAt).toBeLessThan(180);
	});

	it("rejects at the timeout even when timeout cleanup never settles", async () => {
		const start = performance.now();
		await expect(
			withTimeout(new Promise<never>(() => {}), 40, "hung promise", {
				onTimeout: () => new Promise<void>(() => {}),
			}),
		).rejects.toThrow("timeout after 40ms: hung promise");
		expect(performance.now() - start).toBeLessThan(180);
	});

	it("nextWithTimeout still rejects when iterator return hangs", async () => {
		const iter: AsyncIterator<Uint8Array> = {
			next: () => new Promise<IteratorResult<Uint8Array>>(() => {}),
			return: () => new Promise<IteratorResult<Uint8Array>>(() => {}),
		};
		const start = performance.now();
		await expect(nextWithTimeout(iter, 40, "iterator next")).rejects.toThrow(
			"timeout after 40ms: iterator next",
		);
		expect(performance.now() - start).toBeLessThan(180);
	});

	it("readWithTimeout releases the reader even when cancel hangs", async () => {
		let released = false;
		let cancelCalled = false;
		const reader = {
			read: () => new Promise<{ done: boolean; value?: Uint8Array }>(() => {}),
			cancel: () => {
				cancelCalled = true;
				return new Promise<void>(() => {});
			},
			releaseLock: () => {
				released = true;
			},
		};

		// The cancel never settles, so settling at all proves the read did not
		// wait for it. Timers fire in deadline order however loaded the machine
		// is, so also beating a timer set to the harness's 250 ms cleanup budget
		// proves it did not wait out that budget either.
		const read = readWithTimeout(reader, 40, "reader read").then(
			() => "resolved",
			(error: Error) => error.message,
		);
		const budget = new Promise<string>((resolve) =>
			setTimeout(() => resolve("cleanup budget elapsed"), 250),
		);
		expect(await Promise.race([read, budget])).toBe(
			"timeout after 40ms: reader read",
		);
		expect(cancelCalled).toBe(true);
		expect(released).toBe(true);
	});

	it("waitFor uses a monotonic clock even if Date.now jumps forward", async () => {
		const originalDateNow = Date.now;
		let dateNowCalls = 0;
		let reads = 0;

		Date.now = () => {
			dateNowCalls += 1;
			return dateNowCalls === 1 ? 0 : 1_000_000;
		};

		try {
			const result = await waitFor(
				() => {
					reads += 1;
					return reads;
				},
				(value) => value >= 3,
				80,
				5,
				"monotonic waitFor",
			);
			expect(result).toBe(3);
		} finally {
			Date.now = originalDateNow;
		}
	});
});

describe("bounded wait policy scanner", () => {
	it("scans the addon interop server by default", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"tools/interop/addon-server.ts",
			`
export async function consume(stream: AsyncIterable<Uint8Array>) {
	for await (const chunk of stream) {
		return chunk;
	}
}
`,
		);

		const result = runDefaultScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("tools/interop/addon-server.ts");
		expect(result.stderr).toContain("for await loop without deadline guard");
	});

	it("scans .mjs and .js targets for the same bounded-wait violations", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"tools/interop/run-iwa.mjs",
			`
export async function consume(stream) {
	for await (const chunk of stream) {
		return chunk;
	}
}
`,
		);
		writeFixture(
			root,
			"examples/webtransport-wasm-iwa/app.js",
			`
export async function read(reader) {
	return await reader.read();
}
`,
		);

		const result = runDefaultScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("tools/interop/run-iwa.mjs");
		expect(result.stderr).toContain("examples/webtransport-wasm-iwa/app.js");
		expect(result.stderr).toContain("for await loop without deadline guard");
		expect(result.stderr).toContain("read() outside canonical bounded helper");
	});

	it("allows only the exact canonical helper files", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/helpers/harness.ts",
			`
export async function nextWithTimeout(iter: AsyncIterator<Uint8Array>) {
	return await Promise.resolve(iter.next());
}

export async function readWithTimeout(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await Promise.resolve(reader.read());
}
`,
		);
		writeFixture(
			root,
			"tools/interop/browser-helpers.ts",
			`
export async function readWithTimeout(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await reader.read();
}

export const BROWSER_READ_WITH_TIMEOUT_SOURCE = readWithTimeout.toString();
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(0);
		expect(result.stderr).toBe("");
	});

	it("rejects fake helper names outside the canonical helper path", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/helpers/harness.ts",
			`
export async function nextWithTimeout(iter: AsyncIterator<Uint8Array>) {
	return await iter.next();
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/fake-helper.test.ts",
			`
async function nextWithTimeout(iter: AsyncIterator<Uint8Array>) {
	return await iter.next();
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("outside canonical bounded helper");
		expect(result.stderr).toContain("fake-helper.test.ts");
	});

	it("rejects extracted promises, then-chains, bind aliases, and destructured aliases", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/helpers/harness.ts",
			`
export async function nextWithTimeout(iter: AsyncIterator<Uint8Array>) {
	return await iter.next();
}

export async function readWithTimeout(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await reader.read();
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/extracted-promise.test.ts",
			`
export async function consume(reader: ReadableStreamDefaultReader<Uint8Array>) {
	const pending = reader.read();
	return await pending;
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/then-chain.test.ts",
			`
export async function consume(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return reader.read().then((value) => value);
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/bind-alias.test.ts",
			`
export async function consume(reader: ReadableStreamDefaultReader<Uint8Array>) {
	const readLater = reader.read.bind(reader);
	return await readLater();
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/destructured-alias.test.ts",
			`
export async function consume(iter: AsyncIterator<Uint8Array>) {
	const { next: advance } = iter;
	return await advance();
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("extracted-promise.test.ts");
		expect(result.stderr).toContain("then-chain.test.ts");
		expect(result.stderr).toContain("bind-alias.test.ts");
		expect(result.stderr).toContain("destructured-alias.test.ts");
	});

	it("rejects open-ended for await loops", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/helpers/harness.ts",
			`
export async function readWithTimeout(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await reader.read();
}
`,
		);
		writeFixture(
			root,
			"packages/webtransport/test/for-await.test.ts",
			`
export async function consume(stream: AsyncIterable<Uint8Array>) {
	for await (const chunk of stream) {
		return chunk;
	}
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("for await loop without deadline guard");
		expect(result.stderr).toContain("for-await.test.ts");
	});

	it("allows a synchronous next(deadlineMs) call that is not awaited", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/sync-next.test.ts",
			`
export function drain(reader: { next(ms: number): unknown }) {
	const record = reader.next(50);
	return record === null ? reader.next(10) : record;
}
`,
		);

		const result = runScanner(root);
		expect(result.stderr).toBe("");
		expect(result.status).toBe(0);
	});

	it("still rejects an awaited argument-less next()", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/await-next.test.ts",
			`
export async function pull(iter: AsyncIterator<Uint8Array>) {
	return await iter.next();
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("await-next.test.ts");
		expect(result.stderr).toContain("next() outside canonical bounded helper");
	});

	it("still rejects an awaited next(deadlineMs) because it may be an async iterator", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/await-next-arg.test.ts",
			`
export async function pull(reader: { next(ms: number): unknown }) {
	return await reader.next(50);
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("await-next-arg.test.ts");
	});

	it("still rejects an argument-less next() held in a variable and awaited later", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/held-next.test.ts",
			`
export async function pull(iter: AsyncIterator<Uint8Array>) {
	const pending = iter.next();
	return await pending;
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("held-next.test.ts");
	});

	it("rejects a next(deadlineMs) result that is returned, raced, chained or asserted on", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/promise-next-arg.test.ts",
			`
export async function viaReturn(reader: { next(ms: number): Promise<unknown> }) {
	return reader.next(50);
}
export async function viaRace(reader: { next(ms: number): Promise<unknown> }) {
	return Promise.race([reader.next(50), new Promise(() => {})]);
}
export function viaThen(reader: { next(ms: number): Promise<unknown> }) {
	return reader.next(50).then((value) => value);
}
export async function viaAssertion(reader: { next(ms: number): Promise<unknown> }) {
 await expect(reader.next(50)).resolves.toBeDefined();
}
export async function viaRejection(reader: { next(ms: number): Promise<unknown> }) {
 await expect(reader.next(50)).rejects.toThrow();
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr.match(/next\(\) outside canonical/g)?.length).toBe(5);
	});

	it("still rejects an awaited read()", () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/await-read.test.ts",
			`
export async function pull(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await reader.read();
}
export function syncLooking(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return reader.read();
}
`,
		);

		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr.match(/read\(\) outside canonical/g)?.length).toBe(2);
	});

	describe("open-ended annotation in example code", () => {
		const APP = "examples/webtransport-wasm-iwa/app.js";

		it("exempts an annotated open-ended wait under examples/ and counts it in the summary", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				APP,
				`
export async function serve(reader) {
	// bounded-wait: open-ended \u2014 server echo loop runs for the life of the session
	const { done } = await reader.read();
	return done;
}
export async function serveHyphen(reader) {
	// bounded-wait: open-ended - accept loop waits for peers while the session lives
	for await (const chunk of reader) {
		return chunk;
	}
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(0);
			expect(result.stderr).toBe("");
			expect(result.stdout).toContain(`${APP}: 2 annotated open-ended`);
		});

		it("accepts the annotation on the same line as the wait", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				APP,
				`
export async function serve(reader) {
	return await reader.read(); // bounded-wait: open-ended \u2014 echo loop outlives idle periods
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(0);
			expect(result.stdout).toContain(`${APP}: 1 annotated open-ended`);
		});

		it("ignores the annotation in test files and still flags the wait", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				"packages/webtransport/test/annotated.test.ts",
				`
export async function pull(reader: ReadableStreamDefaultReader<Uint8Array>) {
	// bounded-wait: open-ended \u2014 tests must never use this escape hatch
	return await reader.read();
}
`,
			);
			writeFixture(
				root,
				"tools/interop/tests/annotated.ts",
				`
export async function pull(reader: ReadableStreamDefaultReader<Uint8Array>) {
	// bounded-wait: open-ended \u2014 tools must never use this escape hatch
	return await reader.read();
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain("annotated.test.ts");
			expect(result.stderr).toContain("tools/interop/tests/annotated.ts");
			expect(result.stderr.match(/read\(\) outside canonical/g)?.length).toBe(
				2,
			);
		});

		it("rejects an annotation without a reason", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				APP,
				`
export async function a(reader) {
	// bounded-wait: open-ended \u2014
	return await reader.read();
}
export async function b(reader) {
	// bounded-wait: open-ended
	return await reader.read();
}
export async function c(reader) {
	// bounded-wait: open-ended - too short
	return await reader.read();
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(1);
			expect(
				result.stderr.match(/bounded-wait annotation needs a reason/g)?.length,
			).toBe(3);
		});

		it("exempts only the first wait after an annotation", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				APP,
				`
export async function serve(reader) {
	// bounded-wait: open-ended \u2014 echo loop runs for the life of the session
	const first = await reader.read();
	const second = await reader.read();
	return [first, second];
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(1);
			expect(result.stderr.match(/read\(\) outside canonical/g)?.length).toBe(
				1,
			);
			expect(result.stderr).toContain(`${APP}:5:`);
		});

		it("trusts a local readWithTimeout helper in example code but not a raw read beside it", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				APP,
				`
async function readWithTimeout(reader, ms, label) {
	return await Promise.race([reader.read(), new Promise((_, r) => setTimeout(() => r(new Error(label)), ms))]);
}
export async function good(reader) {
	return await readWithTimeout(reader, 1000, "good");
}
export async function bad(reader) {
	return await reader.read();
}
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(1);
			expect(result.stderr.match(/read\(\) outside canonical/g)?.length).toBe(
				1,
			);
			expect(result.stderr).toContain("(in bad)");
		});

		it("does not trust a local readWithTimeout helper outside examples/", () => {
			const root = makeTempRoot();
			writeFixture(
				root,
				"packages/webtransport/test/local-helper.test.ts",
				`
async function readWithTimeout(reader: ReadableStreamDefaultReader<Uint8Array>) {
	return await reader.read();
}
export const x = readWithTimeout;
`,
			);

			const result = runScanner(root);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain("local-helper.test.ts");
		});
	});
});

it("rejects child waits inside plain and interpolated templates", () => {
	const root = makeTempRoot();
	writeFixture(
		root,
		"packages/webtransport/test/child.test.ts",
		[
			"const plain = `await it.next();`;",
			"const body = `const port = ${port}; await reader.read(); for await (const x of stream) consume(x);`;",
		].join("\n"),
	);
	const result = runScanner(root);
	expect(result.status).toBe(1);
	for (const message of [
		"next() outside",
		"read() outside",
		"for await loop without deadline",
	])
		expect(result.stderr).toContain(message);
});

for (const body of [
	"const next=iter.next.bind(iter);await next();",
	"const {read}=reader;await read();",
	"const childWait={boundedChildItems:x=>x};for await(const x of childWait.boundedChildItems(items)) use(x);",
])
	it(`detects unbounded child script: ${body}`, () => {
		const root = makeTempRoot();
		writeFixture(
			root,
			"packages/webtransport/test/alias.test.ts",
			`const child = \`${body}\`;`,
		);
		const result = runScanner(root);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("alias.test.ts:1:");
	});

it("tracks raw wait expressions and scoped promise uses", () => {
	const root = makeTempRoot();
	const cases = [
		["indexedNext", "await iter['next']()", "next"],
		["indexedRead", "await reader['read']()", "read"],
		["groupedRead", "await (reader.read)()", "read"],
		["castRead", "await (reader['read'] as () => unknown)()", "read"],
		["assertedRead", "await reader.read!()", "read"],
		["checkedRead", "await (reader.read satisfies Function)()", "read"],
		["aliased", "const f = reader['read']; await f()", "read"],
		["stored", "const p=iter.next(50);await p", "next"],
		["assigned", "let p; p=iter.next(50);await p", "next"],
		["copied", "const p=iter.next(50); const q=p; await q", "next"],
		["captured", "const p=iter.next(50); return async () => await p", "next"],
		["conditional", "await (flag?iter.next(50):null)", "next"],
		["alternative", "await (flag?null:iter.next(50))", "next"],
		["fallback", "await (other ?? iter.next(50))", "next"],
		["guarded", "await (flag && iter.next(50))", "next"],
		["choice", "await (iter.next(50) || other)", "next"],
		["sequence", "await (safe(), iter.next(50))", "next"],
		["chain", "const p=iter.next(50); p['then'](consume)", "next"],
		["race", "const p=iter.next(50); await Promise.resolve(p)", "next"],
		["returned", "const p=iter.next(50); return p", "next"],
		[
			"closedOver",
			"const f=async()=>await p;const p=iter.next(50); await f()",
			"next",
		],
		["indexedResolve", "Promise['resolve'](iter.next(50))", "next"],
		["typeAssert", "await (<Function>reader.read)()", "read"],
		["indexedBind", "reader.read['bind'](reader)", "read.bind"],
	] as const;
	const safe = [
		"const p = (reader['next'])(50); consume(p)",
		"const p = reader.next(50); { const p = safe(); await p }",
		"const p = reader.next(50); return async (p) => await p",
		"const f = reader.read; { const f = safe; await f() }",
		"const f = reader.read; return async (f) => await f()",
		"await (reader.next(50) ? safe() : other)",
		"await (reader.next(50), safe())",
		"await (reader.next(50) && safe())",
		"const p = flag ? reader.next(50) : null; consume(p)",
		"const p = reader.next(50); await obj.p",
	];
	writeFixture(
		root,
		"packages/webtransport/test/raw.test.ts",
		[
			...cases.map(([name, body]) => `async function ${name}(){${body}}`),
			...safe.map((body, index) => `async function safe${index}(){${body}}`),
		].join("\n"),
	);
	const result = runScanner(root);
	expect(result.status).toBe(1);
	const observed = result.stderr
		.trim()
		.split("\n")
		.slice(1)
		.map((line) =>
			line.replace(
				/^.*raw\.test\.ts:(\d+):\d+ (?:alias for )?(next|read(?:\.bind)?)\(\) outside canonical bounded helper.*$/,
				"$1 $2",
			),
		);
	for (const [index, [name, , method]] of cases.entries()) {
		expect(observed, `missing wait ${name}`).toContain(
			`${index + 1} ${method}`,
		);
	}
	for (const [i] of safe.entries()) {
		expect(
			observed.some((hit) => hit.startsWith(`${cases.length + i + 1} `)),
			`unexpected wait safe${i}`,
		).toBe(false);
	}
	expect(observed).toEqual(
		cases.map(([, , method], index) => `${index + 1} ${method}`),
	);
});
