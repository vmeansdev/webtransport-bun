import { describe, expect, test } from "bun:test";
import { E_INVALID_ARGUMENT } from "../../../src/shared/errors.js";
import {
	connectWasm,
	createWasmServer,
	normalizeWasmEndpointOptions,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const MAX_STREAMS = 65_536;
const invalidArgument = { code: E_INVALID_ARGUMENT };

function thrownBy(fn: () => unknown): unknown {
	try {
		fn();
	} catch (error) {
		return error;
	}
	return undefined;
}
const MAX_TIMER_MS = 2_147_483_647;

const streamFields = [
	"maxStreamsPerSessionBidi",
	"maxStreamsPerSessionUni",
] as const;
const timerFields = [
	"backpressureTimeoutMs",
	"handshakeTimeoutMs",
	"idleTimeoutMs",
] as const;

// handshakeTimeoutMs must stay <= idleTimeoutMs and the per-session stream
// caps <= maxStreamsGlobal, so the sibling fields move with the one under test.
function limitsFor(field: string, value: number) {
	return {
		maxStreamsGlobal: 0xffff_ffff,
		...(field === "handshakeTimeoutMs" ? { idleTimeoutMs: MAX_TIMER_MS } : {}),
		[field]: value,
	};
}

describe("wasm limit ceilings", () => {
	for (const field of [...streamFields, ...timerFields]) {
		const ceiling = streamFields.includes(field as never)
			? MAX_STREAMS
			: MAX_TIMER_MS;
		test(`${field}: ceiling accepted, above it rejected synchronously`, () => {
			expect(
				normalizeWasmEndpointOptions({ limits: limitsFor(field, ceiling) })
					.limits[field],
			).toBe(ceiling);
			for (const bad of [ceiling + 1, 1e9, Number.MAX_SAFE_INTEGER]) {
				if (bad <= ceiling) continue;
				expect(
					thrownBy(() =>
						normalizeWasmEndpointOptions({ limits: limitsFor(field, bad) }),
					),
				).toMatchObject({
					...invalidArgument,
					message: expect.stringContaining(
						`limits.${field} must be <= ${ceiling}`,
					),
				});
			}
		});

		test.skipIf(!wasmAvailable)(
			`${field}: server and client option paths reject above the ceiling`,
			async () => {
				const relay = new InMemoryRelay();
				const limits = limitsFor(field, ceiling + 1);
				expect(
					thrownBy(() =>
						createWasmServer(
							wasm,
							relay.endpoint({ address: "127.0.0.1", port: 4400 }),
							() => {},
							"127.0.0.1:4400",
							"127.0.0.1:0",
							{ limits },
						),
					),
				).toMatchObject(invalidArgument);
				await expect(
					connectWasm(
						wasm,
						relay.endpoint({ address: "127.0.0.1", port: 4401 }),
						"localhost",
						"127.0.0.1:4401",
						"127.0.0.1:4400",
						{ limits },
					),
				).rejects.toMatchObject(invalidArgument);
			},
		);
	}

	test.skipIf(!wasmAvailable)(
		"a server created with 65,536 streams per session accepts a connection and closes promptly",
		async () => {
			const relay = new InMemoryRelay();
			const accepted: WasmSession[] = [];
			const limits = {
				maxStreamsPerSessionBidi: MAX_STREAMS,
				maxStreamsPerSessionUni: MAX_STREAMS,
				maxStreamsGlobal: 100_000,
			};
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4410 }),
				(session) => accepted.push(session),
				"127.0.0.1:4410",
				"127.0.0.1:4411",
				{ limits },
			);
			const started = performance.now();
			const { session, manager } = await Promise.race([
				connectWasm(
					wasm,
					relay.endpoint({ address: "127.0.0.1", port: 4411 }),
					"localhost",
					"127.0.0.1:4411",
					"127.0.0.1:4410",
					{ limits },
				),
				Bun.sleep(5000).then(() => {
					throw new Error("connect did not finish within 5 s");
				}),
			]);
			await Promise.race([
				session.ready,
				Bun.sleep(5000).then(() => {
					throw new Error("ready did not settle within 5 s");
				}),
			]);
			expect(accepted.length).toBe(1);
			session.close();
			await withTimeout(
				Promise.all([
					session.closed,
					accepted[0]!.closed,
					manager.close(),
					server.close(),
				]),
				5000,
				"maximum stream limit shutdown",
			);
			expect(performance.now() - started).toBeLessThan(5000);
		},
	);
});
