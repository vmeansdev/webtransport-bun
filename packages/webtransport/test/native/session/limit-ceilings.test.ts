/**
 * Stream-limit ceiling and millisecond bounds (audit N4, N5): quinn allocates
 * per permitted remote stream at connection creation, so a huge
 * maxStreamsPerSession* hangs the runtime; JS timers fire after 1 ms for a
 * delay >= 2^31. Both are rejected up front with E_INVALID_ARGUMENT.
 */
import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
} from "../../../src/index.js";
import { nextPort } from "../../helpers/network.js";

const STREAM_KEYS = [
	"maxStreamsPerSessionBidi",
	"maxStreamsPerSessionUni",
] as const;
const MS_KEYS = [
	"backpressureTimeoutMs",
	"handshakeTimeoutMs",
	"idleTimeoutMs",
	"keepAliveIntervalMs",
	"streamIdleWarningMs",
] as const;
const STREAM_CEILING = 65_536;
const MS_CEILING = 2 ** 31 - 1;

const within = <T>(p: Promise<T>, ms: number, what: string): Promise<T> =>
	Promise.race([
		p,
		Bun.sleep(ms).then(() => {
			throw new Error(`${what} did not settle within ${ms} ms`);
		}),
	]);

const rejectsInvalid = async (key: string, bad: number): Promise<void> => {
	const err = await within(
		connect("https://127.0.0.1:1", {
			tls: { insecureSkipVerify: true },
			limits: { [key]: bad } as never,
		}).then(
			() => undefined,
			(e: unknown) => e,
		),
		3000,
		`connect with ${key}=${bad}`,
	);
	expect(err).toMatchObject({ code: E_INVALID_ARGUMENT });
};

const server = (limits: Record<string, unknown>, port = 0) =>
	createServer({
		host: "127.0.0.1",
		port,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
		limits,
	} as never);

describe("maxStreamsPerSession ceiling", () => {
	for (const key of STREAM_KEYS) {
		it(`createServer and connect reject limits.${key} above ${STREAM_CEILING}`, async () => {
			for (const bad of [
				STREAM_CEILING + 1,
				1_000_000_000,
				2 ** 32,
				Number.MAX_SAFE_INTEGER,
			]) {
				expect(() => server({ [key]: bad })).toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: limits\\.${key} must be <=`),
				);
				await rejectsInvalid(key, bad);
			}
		});

		it(`createServer accepts limits.${key} at ${STREAM_CEILING}`, async () => {
			const ok = server({ [key]: STREAM_CEILING });
			await within(ok.close(), 5000, "close");
		});
	}

	it("a server at the ceiling accepts a connection and closes promptly", async () => {
		const port = nextPort(26480, 3000);
		const limits = {
			maxStreamsPerSessionBidi: STREAM_CEILING,
			maxStreamsPerSessionUni: STREAM_CEILING,
		};
		const srv = server(limits, port);
		try {
			const session = await within(
				connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
					limits,
				}),
				8000,
				"connect at the ceiling",
			);
			session.close();
		} finally {
			await within(srv.close(), 5000, "server close");
		}
	});
});

describe("millisecond option bound", () => {
	for (const key of MS_KEYS) {
		it(`limits.${key} accepts 2^31-1 and rejects 2^31`, async () => {
			const ok = server({ [key]: MS_CEILING });
			await within(ok.close(), 5000, "close");
			for (const bad of [2 ** 31, 2 ** 32, Number.MAX_SAFE_INTEGER]) {
				expect(() => server({ [key]: bad })).toThrow(
					new RegExp(`^${E_INVALID_ARGUMENT}: limits\\.${key} must be <=`),
				);
				await rejectsInvalid(key, bad);
			}
		});
	}

	it("connect with handshakeTimeoutMs 2^31-1 succeeds and emits no TimeoutOverflowWarning", async () => {
		const warnings: string[] = [];
		const onWarning = (w: Error) => warnings.push(w.name);
		process.on("warning", onWarning);
		const port = nextPort(26480, 3000);
		const srv = server({}, port);
		try {
			const session = await within(
				connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: MS_CEILING },
				}),
				8000,
				"connect",
			);
			session.close();
			await Bun.sleep(50);
			expect(warnings).not.toContain("TimeoutOverflowWarning");
		} finally {
			process.off("warning", onWarning);
			await within(srv.close(), 5000, "server close");
		}
	});
});
