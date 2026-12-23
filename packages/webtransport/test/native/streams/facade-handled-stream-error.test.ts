/**
 * A W3C facade stream reports its errors through rejected promises, and the
 * application has no access to the Node stream underneath. A failure the
 * application handled through those promises is not an unhandled stream
 * error: no "[webtransport] unhandled ... stream error" warning, and no
 * uncaught exception under strict stream errors.
 */
import { afterAll, beforeAll, describe, expect, it, spyOn } from "bun:test";
import {
	createServer,
	type ServerSession,
	WebTransport,
	WebTransportError,
} from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { childResult, runChild } from "../../helpers/child.js";
import {
	readWithTimeout,
	sleep,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";

const WAIT_MS = 5000;

describe("handled facade stream errors", () => {
	let server: ReturnType<typeof createServer>;
	let port: number;
	const sessions: ServerSession[] = [];
	let cleanupCert = () => {};

	beforeAll(() => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		if (!cert) throw new Error("certificate generation failed");
		cleanupCert = cert.cleanup;
		server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (s) => {
				sessions.push(s);
			},
		});
		port = server.address.port;
	});
	afterAll(async () => {
		await server.close();
		cleanupCert();
	});

	const stopsSending = async (kind: "bidi" | "uni") => {
		const wt = new WebTransport(`https://127.0.0.1:${port}/`, {
			tls: { insecureSkipVerify: true },
		});
		await withTimeout(wt.ready, WAIT_MS, "client ready");
		await waitFor(
			() => sessions.length,
			(count) => count > 0,
			WAIT_MS,
			5,
			"server session",
		);
		const session = sessions.shift()!;
		const writable =
			kind === "bidi"
				? (await wt.createBidirectionalStream()).writable
				: await wt.createUnidirectionalStream();
		const writer = writable.getWriter();
		writer.closed.catch(() => {});
		await writer.write(new Uint8Array([1]));
		const incoming: ReadableStream<Uint8Array> | undefined =
			kind === "bidi"
				? (
						await readWithTimeout(
							session.incomingBidirectionalStreams.getReader(),
							WAIT_MS,
							"incoming",
						)
					).value?.readable
				: (
						await readWithTimeout(
							session.incomingUnidirectionalStreams.getReader(),
							WAIT_MS,
							"incoming",
						)
					).value;
		if (!incoming) throw new Error("incoming stream missing");
		await withTimeout(incoming.cancel(41), WAIT_MS, "cancel incoming");
		let failure: unknown;
		for (let i = 0; i < 200 && failure === undefined; i++) {
			failure = await writer.write(new Uint8Array(1024)).then(
				() => undefined,
				(err: unknown) => err ?? "rejected",
			);
			if (failure === undefined) await sleep(5);
		}
		await sleep(100);
		wt.close();
		return { failure, writable };
	};

	for (const kind of ["bidi", "uni"] as const) {
		it(`a ${kind} write rejection the application caught is not reported`, async () => {
			const warn = spyOn(console, "warn");
			try {
				const { failure, writable } = await stopsSending(kind);
				expect(
					failure,
					"application must receive WebTransportError",
				).toBeInstanceOf(WebTransportError);
				expect(failure).toMatchObject({
					code: "E_STOP_SENDING",
					source: "stream",
					streamErrorCode: 41,
				});
				expect(
					writable?.locked,
					"retained writable must still own its writer",
				).toBe(true);
				const unhandled = warn.mock.calls.filter((args) =>
					args.some((arg) => String(arg).includes("unhandled")),
				);
				expect(unhandled, "no handled write may warn").toEqual([]);
			} finally {
				warn.mockRestore();
			}
		}, 20_000);
	}
});

const strictBody = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});
const { createServer, WebTransport, WebTransportError } = await import(PUBLIC_MODULE);
const { DEFAULT_STRICT_STREAM_ERRORS } = await import(${JSON.stringify(new URL("../../../src/native/streams/stream-common.ts", import.meta.url).href)});
const { generateCertForNames } = await import(${JSON.stringify(new URL("../../helpers/certs.ts", import.meta.url).href)});
const cert = generateCertForNames(["localhost", "127.0.0.1"]);
const uncaught = [];
process.on("uncaughtException", (e) => uncaught.push(String(e?.code ?? e)));
const sessions = [];
const server = createServer({ port: 0, host: "127.0.0.1", tls: { certPem: cert.certPem, keyPem: cert.keyPem }, onSession: (s) => { sessions.push(s); } });
const wt = new WebTransport("https://127.0.0.1:" + server.address.port + "/", { tls: { insecureSkipVerify: true } });
await wt.ready;
const { writable } = await wt.createBidirectionalStream();
const writer = writable.getWriter();
writer.closed.catch(() => {});
await writer.write(new Uint8Array([1]));
await childWait.waitFor(() => sessions.length, (count) => count > 0, 5000, 5, "session");
const { value } = await childWait.readWithTimeout(sessions[0].incomingBidirectionalStreams.getReader(), 5000, "incoming");
await value.readable.cancel(41);
let failure;
for (let i = 0; i < 200 && failure === undefined; i++) {
	failure = await writer.write(new Uint8Array(1024)).then(() => undefined, (e) => ({typed:e instanceof WebTransportError,code:e?.code,source:e?.source,streamErrorCode:e?.streamErrorCode}));
	if (failure === undefined) await Bun.sleep(5);
}
await Bun.sleep(200);
wt.close();
await server.close();
cert.cleanup();
report({ failure, uncaught, held:writable.locked, strict:DEFAULT_STRICT_STREAM_ERRORS });
`;

describe("handled facade stream errors under strict stream errors", () => {
	it("do not become uncaught exceptions", async () => {
		const run = await runChild(
			strictBody,
			{
				WEBTRANSPORT_STRICT_STREAM_ERRORS: "1",
				WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS: "0",
			},
			25000,
		);
		const result = childResult(run);
		expect(result.strict, "strict mode must be enabled in the child").toBe(
			true,
		);
		expect(run.stderr, "strict handled errors must not warn").not.toContain(
			"unhandled",
		);
		expect(result.failure).toEqual({
			typed: true,
			code: "E_STOP_SENDING",
			source: "stream",
			streamErrorCode: 41,
		});
		expect(result.held).toBe(true);
		expect(result.uncaught).toEqual([]);
	}, 30_000);
});
