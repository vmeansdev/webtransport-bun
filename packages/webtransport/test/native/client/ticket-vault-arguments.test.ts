/**
 * `exportTicketVault()` and `importTicketVault()` check the identity fields
 * they read (`tls`, `serverCertificateHashes`) and their positional
 * arguments as `connect()` checks its options: a malformed value is
 * `E_INVALID_ARGUMENT` (another hash algorithm `E_UNSUPPORTED_ARGUMENT`),
 * never a raw `TypeError`, a plain `Error` from the addon, or accepted.
 */

import { describe, expect, spyOn, test } from "bun:test";
import {
	E_INVALID_ARGUMENT,
	E_UNSUPPORTED_ARGUMENT,
	exportTicketVault,
	importTicketVault,
	WebTransportError,
} from "../../../src/index.js";
import { getNativeOrThrow } from "../../../src/native/addon.js";
import { nativeFailure } from "../../helpers/native-failure.js";

function refusal(call: () => unknown): unknown {
	try {
		return { accepted: call() };
	} catch (error) {
		if (!(error instanceof WebTransportError))
			return `${(error as Error).name}: ${(error as Error).message}`;
		return { code: error.code, message: error.message };
	}
}

const invalid = (message: string) => ({
	code: E_INVALID_ARGUMENT,
	message: `E_INVALID_ARGUMENT: ${message}`,
});

const BOTH: [string, (opts: unknown) => unknown][] = [
	["exportTicketVault", (opts) => exportTicketVault(opts as never)],
	["importTicketVault", (opts) => importTicketVault("token", opts as never)],
];

describe("ticket vault identity options", () => {
	for (const [name, call] of BOTH) {
		test(`${name} refuses a malformed tls identity`, () => {
			for (const caPem of [5, true, {}, [], ""]) {
				expect(refusal(() => call({ tls: { caPem } }))).toEqual(
					invalid("tls.caPem must be a non-empty string or Uint8Array"),
				);
			}
			for (const serverName of [5, true, {}, ""]) {
				expect(refusal(() => call({ tls: { serverName } }))).toEqual(
					invalid("tls.serverName must be a non-empty string"),
				);
			}
			expect(
				refusal(() => call({ tls: { caPem: "x", insecureSkipVerify: true } })),
			).toEqual(
				invalid("tls.caPem and tls.insecureSkipVerify are mutually exclusive"),
			);
		});

		test(`${name} refuses malformed serverCertificateHashes`, () => {
			for (const hashes of [5, "x", {}]) {
				expect(
					refusal(() => call({ serverCertificateHashes: hashes })),
				).toEqual(invalid("serverCertificateHashes must be an array"));
			}
			const md5 = refusal(() =>
				call({
					serverCertificateHashes: [
						{ algorithm: "md5", value: new Uint8Array(32) },
					],
				}),
			) as { code: string };
			expect(md5.code).toBe(E_UNSUPPORTED_ARGUMENT);
			const short = refusal(() =>
				call({
					serverCertificateHashes: [
						{ algorithm: "sha-256", value: new Uint8Array(3) },
					],
				}),
			) as { code: string };
			expect(short.code).toBe(E_INVALID_ARGUMENT);
		});
	}

	test("exportTicketVault refuses a serverName that is not a string", () => {
		for (const serverName of [5, true, {}]) {
			expect(refusal(() => exportTicketVault({}, serverName as never))).toEqual(
				invalid("serverName must be a string"),
			);
		}
		expect(refusal(() => exportTicketVault({}, null as never))).toEqual(
			invalid("serverName must not be null"),
		);
		expect(refusal(() => exportTicketVault({}, "a.example"))).toEqual({
			accepted: null,
		});
	});

	test("exportTicketVault refuses a serverName the TLS stack does not take", () => {
		for (const serverName of ["bad name", "a..example", "-x.example"]) {
			expect(refusal(() => exportTicketVault({}, serverName))).toEqual(
				invalid(`invalid vault serverName: ${serverName}`),
			);
		}
	});

	test("importTicketVault maps an addon refusal to WebTransportError", () => {
		const addon = getNativeOrThrow();
		const stub = spyOn(addon, "importZeroRttVault").mockImplementation(() => {
			throw nativeFailure("E_INVALID_ARGUMENT: invalid identity");
		});
		try {
			expect(refusal(() => importTicketVault("token"))).toEqual(
				invalid("invalid identity"),
			);
		} finally {
			stub.mockRestore();
		}
	});

	test("importTicketVault refuses a token that is not a string", () => {
		for (const token of [5, true, {}, null, undefined]) {
			expect(refusal(() => importTicketVault(token as never))).toEqual(
				invalid("token must be a string"),
			);
		}
		expect(refusal(() => importTicketVault("wt0rtt-vault-bogus"))).toEqual({
			accepted: false,
		});
	});
});
