/**
 * Tests of test/cross-engine/close-waits-for-fin-ack-{native,wasm}-server.test.ts
 * over the rig in fin-ack-rig.ts.
 */
import { describe, expect, test } from "bun:test";
import {
	drain,
	finAckRig,
	type Kind,
	openPair,
	outcome,
	type Side,
	sleep,
} from "./fin-ack-rig.js";
import { readWithTimeout, withTimeout } from "./harness.js";
import { type Engine, WAIT_MS } from "./session-end-writers.js";
import { wasmAvailable } from "./wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const SIDES: Side[] = ["client", "server"];
const KINDS: Kind[] = ["uni", "bidi"];
const PAYLOAD = 512 * 1024;
const PENDING_MS = 600;

const peerOf = (side: Side): Side => (side === "client" ? "server" : "client");

type Rig = Awaited<ReturnType<typeof finAckRig>>;

/** One stream of each kind from `side`, each with the peer's reader. */
async function pairsFrom(rig: Rig, side: Side) {
	const sender = rig.ends[side];
	const receiver = rig.ends[peerOf(side)];
	const pairs = [];
	for (const kind of KINDS) {
		pairs.push({ kind, ...(await openPair(sender, receiver, kind)) });
	}
	return pairs;
}

async function withRig(
	server: Engine,
	client: Engine,
	idle: boolean,
	body: (rig: Rig) => Promise<void>,
) {
	const cleanups: (() => unknown)[] = [];
	try {
		await body(await finAckRig(server, client, cleanups, idle));
	} finally {
		for (const fn of cleanups.reverse()) {
			try {
				await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
			} catch {}
		}
	}
}

/** Each pending close() of `side`'s streams once `end` ran, by stream kind. */
async function closeAfter(
	server: Engine,
	client: Engine,
	side: Side,
	idle: boolean,
	end: (rig: Rig, pairs: Awaited<ReturnType<typeof pairsFrom>>) => unknown,
) {
	const seen: Record<string, unknown> = {};
	await withRig(server, client, idle, async (rig) => {
		const pairs = await pairsFrom(rig, side);
		for (const p of pairs)
			await readWithTimeout(p.reader, WAIT_MS, "first byte");
		rig.cut(side);
		const closes = pairs.map((p) => p.writer.close());
		for (const c of closes) c.catch(() => {});
		await sleep(200);
		await end(rig, pairs);
		const settled = await Promise.all(closes.map((c) => outcome(c, 8000)));
		for (const [i, p] of pairs.entries())
			seen[`${side} ${p.kind}`] = settled[i];
	});
	expect(Object.keys(seen).sort()).toEqual([`${side} bidi`, `${side} uni`]);
	return seen;
}

function expectEvery(seen: Record<string, unknown>, expected: object) {
	for (const [what, got] of Object.entries(seen))
		expect({ what, ...(got as object) }).toEqual({ what, ...expected });
}

/**
 * The suite's tests for every client engine against a `server` engine; each
 * server engine has its own file so the two halves run in parallel.
 */
export function describeCloseWaitsForFinAck(server: Engine) {
	const PAIRS = ENGINES.map((client) => ({ server, client }));

	describe.skipIf(!wasmAvailable)(
		"writer.close() waits for the FIN ack",
		() => {
			for (const { server, client } of PAIRS) {
				const pair = `${client} client → ${server} server`;

				test(`${pair}: close() stays pending while the peer cannot ack, then resolves`, async () => {
					for (const side of SIDES) {
						await withRig(server, client, false, async (rig) => {
							const pairs = await pairsFrom(rig, side);
							rig.cut(side);
							for (const p of pairs)
								await withTimeout(
									p.writer.write(new Uint8Array(4096)),
									WAIT_MS,
									"write",
								);
							const closes = pairs.map((p) => p.writer.close());
							for (const c of closes) c.catch(() => {});
							const early = await Promise.all(
								closes.map((c) => outcome(c, PENDING_MS)),
							);
							rig.cut(side, false);
							const late = await Promise.all(
								closes.map((c) => outcome(c, WAIT_MS)),
							);
							const read = await Promise.all(
								pairs.map((p) => drain(p.reader, WAIT_MS)),
							);
							for (const [i, p] of pairs.entries()) {
								const what = `${side} ${p.kind}`;
								expect({ what, ...early[i] }).toEqual({
									what,
									settled: "pending",
								});
								expect({ what, ...late[i] }).toEqual({
									what,
									settled: "resolved",
								});
								expect({ what, ...read[i] }).toEqual({
									what,
									bytes: 1 + 4096,
									end: "fin",
								});
							}
						});
					}
				}, 30_000);

				test(`${pair}: once close() resolved the peer has every byte, even if the path dies`, async () => {
					for (const side of SIDES)
						for (const kind of KINDS)
							await withRig(server, client, false, async (rig) => {
								const { writer, reader } = await openPair(
									rig.ends[side],
									rig.ends[peerOf(side)],
									kind,
								);
								const read = drain(reader, 15_000);
								await withTimeout(
									writer.write(new Uint8Array(PAYLOAD)),
									10_000,
									"write",
								);
								const closed = await outcome(writer.close(), 10_000);
								// Nothing more reaches the peer once close() resolved.
								rig.cutBoth();
								const what = `${side} ${kind}`;
								expect({ what, ...closed }).toEqual({
									what,
									settled: "resolved",
								});
								expect({ what, ...(await read) }).toEqual({
									what,
									bytes: 1 + PAYLOAD,
									end: "fin",
								});
							});
				}, 90_000);

				for (const side of SIDES) {
					test(`${pair}, ${side} sends: the peer's STOP_SENDING before the ack rejects close() with its code`, async () => {
						const seen = await closeAfter(
							server,
							client,
							side,
							false,
							(_rig, pairs) =>
								Promise.all(
									pairs.map((p) => p.reader.cancel(5).catch(() => {})),
								),
						);
						expectEvery(seen, {
							settled: "rejected",
							code: "E_STOP_SENDING",
							sec: 5,
						});
					}, 30_000);

					test(`${pair}, ${side} sends: the peer closing the session before the ack rejects close() with E_SESSION_CLOSED`, async () => {
						const seen = await closeAfter(server, client, side, false, (rig) =>
							rig.closeSession(peerOf(side)),
						);
						expectEvery(seen, {
							settled: "rejected",
							code: "E_SESSION_CLOSED",
							sec: null,
						});
					}, 30_000);

					test(`${pair}, ${side} sends: closing its own session or the idle timeout before the ack rejects close() with E_SESSION_CLOSED`, async () => {
						const local = await closeAfter(
							server,
							client,
							side,
							true,
							(rig) => {
								rig.cutBoth();
								rig.closeSession(side);
							},
						);
						const idle = await closeAfter(server, client, side, true, (rig) =>
							rig.cutBoth(),
						);
						for (const seen of [local, idle])
							expectEvery(seen, {
								settled: "rejected",
								code: "E_SESSION_CLOSED",
								sec: null,
							});
					}, 30_000);

					test(`${pair}, ${side} sends: close() after the peer's STOP_SENDING rejects with its code`, async () => {
						await withRig(server, client, false, async (rig) => {
							const pairs = await pairsFrom(rig, side);
							for (const p of pairs) await p.reader.cancel(5).catch(() => {});
							await sleep(300);
							for (const p of pairs) {
								const what = `${side} ${p.kind}`;
								expect({
									what,
									...(await outcome(p.writer.close(), WAIT_MS)),
								}).toEqual({
									what,
									settled: "rejected",
									code: "E_STOP_SENDING",
									sec: 5,
								});
							}
						});
					}, 30_000);
				}
			}
		},
	);
}
