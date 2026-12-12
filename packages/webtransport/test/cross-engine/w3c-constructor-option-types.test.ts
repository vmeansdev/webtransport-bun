/**
 * The W3C constructors check `strictW3CErrors` as they check their other
 * booleans, and `new WebTransport(url)` checks each `serverCertificateHashes`
 * entry as `connect()` does. Until 1.0.0 a non-boolean `strictW3CErrors`
 * (`1`, `"yes"`) read as `false` on all three constructors, and a `null` or
 * non-object pin entry threw a raw `TypeError` or `E_UNSUPPORTED_ARGUMENT`.
 */

import { describe, expect, test } from "bun:test";
import {
	connect,
	E_INVALID_ARGUMENT,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import { WasmWebTransport } from "../../src/wasm/facade/wasm-webtransport.js";

const URL = "https://127.0.0.1:1";
const limits = { handshakeTimeoutMs: 300 };

function refusal(construct: () => unknown): unknown {
	try {
		const made = construct() as { closed?: Promise<unknown>; close?(): void };
		made.closed?.catch(() => {});
		made.close?.();
		return "accepted";
	} catch (error) {
		if (!(error instanceof WebTransportError)) {
			return `${(error as Error).name}: ${(error as Error).message}`;
		}
		return { code: error.code, message: error.message };
	}
}

const invalid = (message: string): { code: string; message: string } => ({
	code: E_INVALID_ARGUMENT,
	message: `E_INVALID_ARGUMENT: ${message}`,
});

// Refused before the session is touched.
const noSession = {} as never;
const constructors: [string, (opts: Record<string, unknown>) => unknown][] = [
	[
		"new WebTransport(url)",
		(opts) => new WebTransport(URL, { limits, ...opts }),
	],
	["new WebTransport(session)", (opts) => new WebTransport(noSession, opts)],
	[
		"new WasmWebTransport(session)",
		(opts) => new WasmWebTransport(noSession, opts),
	],
];

for (const [name, construct] of constructors) {
	describe(name, () => {
		test("refuses a non-boolean strictW3CErrors", () => {
			for (const strictW3CErrors of [1, 0, "yes", null, {}]) {
				expect(refusal(() => construct({ strictW3CErrors }))).toEqual(
					invalid("strictW3CErrors must be a boolean"),
				);
			}
		});
	});
}

describe("serverCertificateHashes entries", () => {
	for (const entry of [null, 5, "x", []]) {
		test(`new WebTransport(url) refuses ${JSON.stringify(entry)} as connect() does`, async () => {
			const expected = invalid(
				`serverCertificateHashes[0] must ${entry === null ? "not be null" : "be an object"}`,
			);
			expect(
				refusal(
					() =>
						new WebTransport(URL, {
							limits,
							serverCertificateHashes: [entry as never],
						}),
				),
			).toEqual(expected);
			let caught: unknown;
			try {
				await connect(URL, {
					limits,
					serverCertificateHashes: [entry as never],
				});
			} catch (error) {
				caught = error;
			}
			const { code, message } = caught as WebTransportError;
			expect({ code, message } as unknown).toEqual(expected);
		});
	}
});

// WebIDL converts `undefined` and `null` to an empty dictionary and throws a
// TypeError for any other non-object; the package gives that refusal its
// E_INVALID_ARGUMENT code and, like
// every container it declares, takes only a plain object. `tls` is a package
// member, so it follows the container rule `limits` already follows there.
describe("non-object options and tls", () => {
	const withOptions: [string, (options: unknown) => unknown][] = [
		["new WebTransport(url)", (o) => new WebTransport(URL, o as never)],
		[
			"new WebTransport(session)",
			(o) => new WebTransport(noSession, o as never),
		],
		[
			"new WasmWebTransport(session)",
			(o) => new WasmWebTransport(noSession, o as never),
		],
	];
	for (const [name, build] of withOptions) {
		test(`${name} refuses a non-object options argument`, () => {
			for (const options of [5, "x", true, [], () => {}, new Map()]) {
				expect(refusal(() => build(options))).toEqual(
					invalid("options must be an object"),
				);
			}
		});
	}

	test("new WebTransport(url) reads a null options argument as omitted", () => {
		expect(refusal(() => new WebTransport(URL, null as never))).toBe(
			"accepted",
		);
	});

	test("new WebTransport(url) refuses a non-object tls as connect() does", async () => {
		for (const tls of [5, "x", true, [], () => {}, null]) {
			expect(
				refusal(() => new WebTransport(URL, { limits, tls } as never)),
			).toEqual(invalid("tls must be an object"));
			if (tls === null) continue;
			let caught: unknown;
			try {
				await connect(URL, { limits, tls } as never);
			} catch (error) {
				caught = error;
			}
			const { code, message } = caught as WebTransportError;
			expect({ code, message } as unknown).toEqual(
				invalid("tls must be an object"),
			);
		}
	});
});
