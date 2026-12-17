import { expect, test } from "bun:test";
import { WebTransportError } from "../../src/index.js";
import {
	endSessionWriters,
	sessionWritable,
} from "../../src/shared/session-writable.js";
import { WAIT_MS, withRig } from "../helpers/engine-parity-rig.js";
import { withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

function result(p: Promise<unknown>) {
	return p.then(
		() => null,
		(e: unknown) => e,
	);
}
async function ended(p: Promise<unknown>, label: string) {
	const error = await withTimeout(p, WAIT_MS, label);
	expect(error, label).toBeInstanceOf(WebTransportError);
	expect(error, label).toMatchObject({
		code: "E_SESSION_CLOSED",
		source: "session",
		streamErrorCode: null,
	});
	return error;
}

for (const engine of ["native", "wasm"] as const) {
	for (const side of ["client", "server"] as const) {
		for (const kind of ["uni", "bidi"] as const) {
			for (const closer of ["client", "server"] as const) {
				test.skipIf(engine === "wasm" && !wasmAvailable)(
					`idle ${engine} ${side} ${kind} after ${closer} close`,
					async () => {
						await withRig(engine, {}, async (rig) => {
							const client = await rig.open();
							const session = await rig.session();
							const from = side === "client" ? client : session;
							const writable =
								kind === "uni"
									? await from.createUnidirectionalStream()
									: (await from.createBidirectionalStream()).writable;
							const writer = writable.getWriter();
							const closed = result(writer.closed);
							await withTimeout(
								writer.write(Uint8Array.of(9)),
								WAIT_MS,
								"initial write",
							);
							if (closer === "client") client.close();
							else session.close();
							await withTimeout(
								Promise.all([client.closed, session.closed]),
								WAIT_MS,
								"both sessions closed",
							);
							// No write or close on the writer can provoke the error under test.
							expect(
								writer.desiredSize,
								"idle send must be errored",
							).toBeNull();
							const failure = await ended(closed, "idle writer closed");
							expect(
								await withTimeout(
									result(writer.write(Uint8Array.of(3))),
									WAIT_MS,
									"write after end",
								),
							).toBe(failure);
							expect(
								await withTimeout(
									result(writer.close()),
									WAIT_MS,
									"close after end",
								),
								"writer close preserves cause",
							).toBe(failure);
						});
					},
					20000,
				);
			}
		}
	}
}

const sink = { async write() {}, async close() {}, abort() {} };
test("independent writers retain their own error mapping across writes and detach", async () => {
	const source = {};
	const wrap = (strict: boolean) =>
		sessionWritable(source, false, strict, sink).getWriter();
	const a = wrap(true),
		b = wrap(false),
		fin = wrap(false),
		cancel = wrap(true);
	const strict = result(a.closed),
		normal = result(b.closed),
		aborted = result(cancel.closed);
	await withTimeout(
		Promise.all([
			a.write(Uint8Array.of(3)),
			b.write(Uint8Array.of(7)),
			fin.close(),
			cancel.abort("stop"),
		]),
		WAIT_MS,
		"four adapters",
	);
	endSessionWriters(source);
	endSessionWriters(source);
	expect(a.desiredSize, "first subscriber").toBeNull();
	expect(b.desiredSize, "second subscriber").toBeNull();
	expect(await ended(strict, "strict subscriber")).toHaveProperty(
		"name",
		"InvalidStateError",
	);
	expect(await ended(normal, "ordinary subscriber")).toHaveProperty(
		"name",
		"WebTransportError",
	);
	expect(await withTimeout(aborted, WAIT_MS, "aborted")).toBe("stop");
	expect(
		await withTimeout(fin.closed, WAIT_MS, "acknowledged FIN"),
	).toBeUndefined();
});

test("late subscriptions error immediately and released locks keep their own error", async () => {
	const source = {};
	const late = sessionWritable(source, true, false, sink);
	const writer = late.getWriter();
	expect(writer.desiredSize, "late subscription").toBeNull();
	const cause = await ended(result(writer.closed), "late subscriber");
	expect(
		await withTimeout(result(late.close()), WAIT_MS, "locked close"),
		"locked close must reject misuse",
	).toBeInstanceOf(TypeError);
	writer.releaseLock();
	expect(
		await withTimeout(result(writer.close()), WAIT_MS, "released close"),
	).toBeInstanceOf(TypeError);
	expect(
		await withTimeout(result(late.close()), WAIT_MS, "direct close"),
		"direct close preserves cause",
	).toBe(cause);
	const replacement = late.getWriter();
	await ended(result(replacement.close()), "replacement writer");
});

for (const Failure of [TypeError, RangeError]) {
	for (const mode of ["conversion", "asynchronous"] as const) {
		test(`session end preserves prior ${mode} error ${Failure.name}`, async () => {
			const source = {};
			const prior = new Failure("chunk rejected");
			const stream = sessionWritable(source, false, false, {
				...sink,
				write() {
					if (mode === "conversion") throw prior;
					return Promise.reject(prior);
				},
			});
			const writer = stream.getWriter();
			const closed = result(writer.closed);
			expect(
				await withTimeout(
					result(writer.write(Uint8Array.of(1))),
					WAIT_MS,
					"bad chunk",
				),
			).toBe(prior);
			endSessionWriters(source);
			expect(await withTimeout(closed, WAIT_MS, "prior failure")).toBe(prior);
			const closeError = await withTimeout(
				result(writer.close()),
				WAIT_MS,
				"errored close",
			);
			expect(
				closeError,
				"prior sink failure uses ordinary writer close semantics",
			).not.toBe(prior);
			expect(closeError).toBeInstanceOf(TypeError);
			writer.releaseLock();
			const directError = await withTimeout(
				result(stream.close()),
				WAIT_MS,
				"errored direct close",
			);
			expect(
				directError,
				"direct close does not replay prior exception",
			).not.toBe(prior);
			expect(
				directError,
				"failed sink detached before session termination",
			).toBeInstanceOf(TypeError);
		});
	}
}

for (const engine of ["native", "wasm"] as const) {
	test.skipIf(engine === "wasm" && !wasmAvailable)(
		`idle ${engine} writer during path loss`,
		async () => {
			await withRig(engine, {}, async (rig) => {
				const { client, cut } = await rig.openCuttable();
				const writer = (await client.createUnidirectionalStream()).getWriter();
				const closed = result(writer.closed);
				await withTimeout(
					writer.write(Uint8Array.of(3)),
					WAIT_MS,
					"before path loss",
				);
				const session = client.closed;
				cut();
				Bun.gc(true);
				const info = await withTimeout(session, WAIT_MS, "idle deadline");
				expect(info).toMatchObject({
					closeCode: 3990,
					reason: "E_SESSION_IDLE_TIMEOUT",
				});
				const error = await ended(closed, "path loss writer");
				expect(writer.desiredSize).toBeNull();
				expect(
					await withTimeout(
						result(writer.write(Uint8Array.of(4))),
						WAIT_MS,
						"post-idle write",
					),
				).toBe(error);
			});
		},
		15000,
	);
}

test("the original closed promise keeps an idle native stream alive", async () => {
	await withRig("native", {}, async (rig) => {
		const { client, cut } = await rig.openCuttable();
		let writer: WritableStreamDefaultWriter<Uint8Array> | undefined = (
			await client.createUnidirectionalStream()
		).getWriter();
		const ref = new WeakRef(writer);
		const promise = writer.closed;
		const observed = result(promise);
		await withTimeout(writer.write(Uint8Array.of(9)), WAIT_MS, "prime");
		writer = undefined;
		cut();
		for (let i = 0; i < 5; i++) {
			await Bun.sleep(50);
			Bun.gc(true);
		}
		expect(ref.deref(), "retain observed writer").toBeDefined();
		expect(ref.deref()?.closed).toBe(promise);
		expect(
			await withTimeout(client.closed, WAIT_MS, "session lost"),
		).toMatchObject({ reason: "E_SESSION_IDLE_TIMEOUT" });
		await ended(observed, "original promise on session end");
	});
}, 15000);

test("observing closed does not pin abandoned or released writers", async () => {
	// A prior Web Streams rejection can retain the finished control in Bun.
	// Use a fresh heap and require proof that the child completed this test.
	if (process.env.WT_WRITER_GC_CHILD !== "1") {
		const child = Bun.spawnSync(
			[
				process.execPath,
				"test",
				import.meta.path,
				"-t",
				"observing closed does not pin",
			],
			{
				env: { ...process.env, WT_WRITER_GC_CHILD: "1" },
				stdout: "pipe",
				stderr: "pipe",
				timeout: 8000,
			},
		);
		expect(child.exitCode, child.stderr.toString()).toBe(0);
		expect(child.stdout.toString().split(/\r?\n/)).toContain(
			"writer ownership checked",
		);
		return;
	}
	// Keep the source reachable after ownership ends. A WeakMap whose
	// key disappears too soon can conceal a retained subscription.
	const retainedSource = {};
	function sample(mode: "forgotten" | "released" | "finished" | "ended") {
		const writer = sessionWritable(
			mode === "forgotten" ? {} : retainedSource,
			false,
			false,
			sink,
		).getWriter();
		const ref = new WeakRef(writer);
		const closed = writer.closed;
		void closed.catch(() => {});
		if (mode === "released") writer.releaseLock();
		if (mode === "finished") void writer.close();
		return { ref, closed: mode === "forgotten" ? undefined : closed };
	}
	// Keep only the pending promise live, alongside the unobserved control.
	function observe() {
		const source = {};
		const writer = sessionWritable(source, false, false, sink).getWriter();
		return {
			source: new WeakRef(source),
			ref: new WeakRef(writer),
			closed: writer.closed,
		};
	}
	const live = observe();
	const records = [
		sample("forgotten"),
		sample("released"),
		sample("finished"),
		sample("ended"),
	] as const;
	if (!records[1].closed || !records[2].closed)
		throw new Error("expected retained terminal promises");
	expect(
		await withTimeout(result(records[1].closed), WAIT_MS, "released promise"),
	).toBeInstanceOf(TypeError);
	expect(
		await withTimeout(records[2].closed, WAIT_MS, "finished promise"),
	).toBeUndefined();
	endSessionWriters(retainedSource);
	if (!records[3].closed) throw Error("missing ended promise");
	await ended(
		result(records[3].closed),
		"session ended before ownership check",
	);
	for (let i = 0; i < 40; i++) {
		await Bun.sleep(10);
		Bun.gc(true);
		if (records.every((r) => !r.ref.deref())) break;
	}
	for (const [index, record] of records.entries())
		expect(
			record.ref.deref(),
			`release unowned writer ${index}`,
		).toBeUndefined();
	expect(
		live.ref.deref(),
		"pending promise retains only the observed writer",
	).toBeDefined();
	endSessionWriters(retainedSource);
	const source = live.source.deref();
	if (!source) throw new Error("observed source disappeared");
	endSessionWriters(source);
	await ended(result(live.closed), "retained writer receives session error");
	console.log("writer ownership checked");
}, 10000);
