import assert from "node:assert/strict";
import { test } from "node:test";
import { ReceiveProgress } from "../packages/webtransport/src/shared/receive-progress.ts";

function pair() {
	const p = new ReceiveProgress();
	let c;
	const s = p.attach(
		new ReadableStream({
			type: "bytes",
			start(x) {
				c = p.controller(x);
			},
			cancel() {
				p.cancelled();
			},
		}),
	);
	return [s, c];
}
test(
	"stream snapshots distinguish fulfilled reads from pending pull-into and discarded bytes",
	{ timeout: 5000 },
	async () => {
		for (const end of ["cancel", "reset", "session", "fulfill"])
			for (const kind of ["min", "align"]) {
				const [s, c] = pair();
				const r = s.getReader({ mode: "byob" });
				const waiting =
					kind === "min"
						? r.read(new Uint8Array(8), { min: 4 })
						: r.read(new Uint16Array(2));
				c.enqueue(new Uint8Array(kind === "min" ? 2 : 1));
				assert.equal((await s.getStats()).bytesRead, 0);
				if (end === "cancel") {
					await r.cancel();
					assert.deepEqual(await waiting, { done: true, value: undefined });
				} else if (end === "fulfill") {
					c.enqueue(new Uint8Array(kind === "min" ? 2 : 1));
					assert.equal(
						(await waiting).value.byteLength,
						kind === "min" ? 4 : 2,
					);
				} else {
					const failure = new Error(end);
					c.error(failure);
					await assert.rejects(waiting, (reason) => reason === failure);
				}
				assert.equal(
					(await s.getStats()).bytesRead,
					end === "fulfill" ? (kind === "min" ? 4 : 2) : 0,
				);
			}
		{
			const [s, c] = pair();
			const reader = new ReadableStreamBYOBReader(s);
			const reading = reader.read(new Uint8Array(8), { min: 4 });
			c.enqueue(new Uint8Array(2));
			assert.deepEqual(await s.getStats(), {});
			await reader.cancel();
			assert.deepEqual(await reading, { done: true, value: undefined });
		}
		for (const mode of ["success", "reject", "iterate"]) {
			const [s, c] = pair();
			c.enqueue(Uint8Array.of(3, 5, 7));
			if (mode === "reject") {
				const failure = new Error("rejected");
				await assert.rejects(
					s.pipeTo(
						new WritableStream({
							write() {
								throw failure;
							},
						}),
					),
					(reason) => reason === failure,
				);
				assert.deepEqual(await s.getStats(), {});
			} else {
				c.close();
				if (mode === "iterate") {
					const iterator = s.values();
					assert.deepEqual(await iterator.next(), {
						done: false,
						value: Uint8Array.of(3, 5, 7),
					});
					assert.deepEqual(await iterator.next(), {
						done: true,
						value: undefined,
					});
				} else {
					const delivered = [];
					await s.pipeTo(
						new WritableStream({
							write(chunk) {
								delivered.push(Array.from(chunk));
							},
						}),
					);
					assert.deepEqual(delivered, [[3, 5, 7]]);
				}
				assert.deepEqual(await s.getStats(), { bytesRead: 3 });
			}
		}
	},
);

test(
	"returning a partial BYOB queue to a default reader preserves the exact balance",
	{ timeout: 5000 },
	async () => {
		const [s, c] = pair();
		const r = s.getReader({ mode: "byob" });
		c.enqueue(Uint8Array.of(1, 2, 3, 4, 5));
		c.close();
		const first = await r.read(new Uint8Array(2));
		assert.deepEqual(first.value, Uint8Array.of(1, 2));
		const snapshot = await s.getStats();
		assert.deepEqual(snapshot, { bytesRead: 2 });
		r.releaseLock();
		assert.deepEqual(await s.getStats(), { bytesRead: 2 });
		const next = s.getReader();
		assert.deepEqual((await next.read()).value, Uint8Array.of(3, 4, 5));
		assert.equal((await next.read()).done, true);
		assert.deepEqual(await s.getStats(), { bytesRead: 5 });
		assert.deepEqual(snapshot, { bytesRead: 2 });
	},
);

test(
	"pipeTo after BYOB release drains the outstanding suffix once",
	{ timeout: 5000 },
	async () => {
		const [s, c] = pair();
		const r = s.getReader({ mode: "byob" });
		c.enqueue(Uint8Array.of(1, 2, 3, 4, 5));
		c.close();
		await r.read(new Uint8Array(2));
		r.releaseLock();
		assert.deepEqual(await s.getStats(), { bytesRead: 2 });
		const delivered = [];
		await s.pipeTo(
			new WritableStream({
				write(chunk) {
					delivered.push(...chunk);
				},
			}),
		);
		assert.deepEqual(delivered, [3, 4, 5]);
		assert.deepEqual(await s.getStats(), { bytesRead: 5 });
	},
);
