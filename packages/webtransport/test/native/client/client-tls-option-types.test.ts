/**
 * A native client's `tls.serverName` and `tls.caPem` of the wrong type are
 * `E_INVALID_ARGUMENT` naming the option, before anything is dialed, on
 * `connect()` and `new WebTransport(url)` alike. Until 1.0.0 a non-string
 * `serverName` was dropped (the connect used the URL host), a non-string
 * `caPem` threw a raw `TypeError` from `TextDecoder`, and a `serverName` no
 * TLS stack accepts as a name was `E_INTERNAL`, and one holding an IP literal
 * or a port changed where the client dialed.
 */

import { describe, expect, test } from "bun:test";
import {
	connect,
	E_INVALID_ARGUMENT,
	WebTransport,
	WebTransportError,
} from "../../../src/index.js";
import { validateClientOptions } from "../../../src/native/options/validate-client.js";
import { withTimeout } from "../../helpers/harness.js";

const URL = "https://127.0.0.1:1";
const limits = { handshakeTimeoutMs: 500 };

type Opener = (tls: Record<string, unknown>) => Promise<unknown>;
const openers: [string, Opener][] = [
	["connect()", (tls) => connect(URL, { tls, limits } as never)],
	[
		"new WebTransport(url)",
		async (tls) => {
			const wt = new WebTransport(URL, { tls, limits } as never);
			wt.closed.catch(() => {});
			await wt.ready;
		},
	],
];

async function refusal(open: () => Promise<unknown>): Promise<unknown> {
	try {
		await withTimeout(open(), 5000, "connect refusal");
		return "accepted";
	} catch (error) {
		if (!(error instanceof WebTransportError)) {
			return `${(error as Error).name}: ${(error as Error).message}`;
		}
		return { code: error.code, message: error.message };
	}
}

const invalid = (message: string) => ({
	code: E_INVALID_ARGUMENT,
	message: `E_INVALID_ARGUMENT: ${message}`,
});

test("checks ASCII SNI length before starting a handshake", () => {
	const label = "a".repeat(63);
	const maximum = [label, label, label, "a".repeat(61)].join(".");
	for (const serverName of [label, maximum, `${maximum}.`]) {
		expect(() => validateClientOptions({ tls: { serverName } })).not.toThrow();
	}
	for (const serverName of [`${label}a`, `${maximum}a`]) {
		expect(() => validateClientOptions({ tls: { serverName } })).toThrow(
			`E_INVALID_ARGUMENT: invalid serverName for SNI: ${serverName}`,
		);
	}
});

for (const [name, open] of openers) {
	describe(name, () => {
		test("refuses a tls.serverName that is not a non-empty string", async () => {
			for (const serverName of [5, true, {}, ""]) {
				expect(await refusal(() => open({ serverName }))).toEqual(
					invalid("tls.serverName must be a non-empty string"),
				);
			}
		});

		test("refuses a tls.serverName no TLS stack takes as a name", async () => {
			const label = "a".repeat(60);
			for (const serverName of [
				"a".repeat(300),
				[label, label, label, label, label].join("."),
			]) {
				const result = await refusal(() => open({ serverName }));
				expect(result).toMatchObject({ code: E_INVALID_ARGUMENT });
				expect((result as { message: string }).message).toStartWith(
					"E_INVALID_ARGUMENT: invalid serverName",
				);
			}
		});

		test("refuses a tls.serverName that is not a DNS name, which would move the dial", async () => {
			// An IP literal (in any spelling the URL parser reads as one) or a
			// port became the dial target instead of the URL host, or was
			// E_INTERNAL; serverName is the SNI only.
			for (const serverName of [
				"127.0.0.1",
				"0x7f.1",
				"2130706433",
				"[::1]",
				"::1",
				"alt.test:1",
				"localhost:443",
			]) {
				const result = await refusal(() => open({ serverName }));
				expect(result).toEqual(
					invalid(`invalid serverName for SNI: ${serverName}`),
				);
			}
		});

		test("refuses a tls.caPem that is not a non-empty string or Uint8Array", async () => {
			for (const caPem of [5, true, {}, "", new Uint8Array(0), [1, 2]]) {
				expect(await refusal(() => open({ caPem }))).toEqual(
					invalid("tls.caPem must be a non-empty string or Uint8Array"),
				);
			}
		});

		test("refuses tls.caPem beside tls.insecureSkipVerify, which would drop it", async () => {
			expect(
				await refusal(() =>
					open({ caPem: "not a pem", insecureSkipVerify: true }),
				),
			).toEqual(
				invalid("tls.caPem and tls.insecureSkipVerify are mutually exclusive"),
			);
		});
	});
}
