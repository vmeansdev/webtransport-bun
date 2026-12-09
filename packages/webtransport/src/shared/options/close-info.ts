import { E_INVALID_ARGUMENT } from "../errors.js";
import type { CloseInfo } from "../types.js";
import { createW3CMappedError } from "./w3c-client-options.js";

const MAX_CLOSE_CODE = 0xffff_ffff;
const MAX_CLOSE_REASON_BYTES = 1024;
const closeReasonEncoder = new TextEncoder();

/**
 * Reject a malformed `close()` argument before any session state changes, on
 * both engines. The wire carries `code` as a u32 and `reason` up to 1024 UTF-8
 * bytes, so out-of-range values would otherwise wrap or be silently truncated
 * while the local `closed` reports the original. `closeCode` is the W3C
 * facade's name for `code`. Our own session APIs (`codeField` `"code"`) refuse
 * any other key, so the W3C spelling `{ closeCode }` cannot pass as a close
 * with no code; the W3C facades ignore unknown keys, as a W3C dictionary does.
 * Pure: loads no addon and no `node:` module.
 */
export function validateCloseInfo(
	info: unknown,
	strictW3CErrors?: boolean,
	codeField = "code",
): void {
	if (info === undefined || info === null) return;
	const fail = (msg: string): never => {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${msg}`,
			strictW3CErrors,
		);
	};
	if (typeof info !== "object") fail("close info must be an object");
	const record = info as Record<string, unknown>;
	if (codeField === "code") {
		for (const key of Object.keys(record)) {
			if (key !== "code" && key !== "reason")
				fail(`unknown close info key "${key}"`);
		}
	}
	const code = record[codeField];
	if (code !== undefined) {
		if (
			typeof code !== "number" ||
			!Number.isInteger(code) ||
			code < 0 ||
			code > MAX_CLOSE_CODE
		)
			fail(
				`${codeField} must be an integer in 0..${MAX_CLOSE_CODE}, got ${String(code)}`,
			);
	}
	const reason = record.reason;
	if (reason !== undefined) {
		if (typeof reason !== "string") fail("reason must be a string");
		// A UTF-16 length of up to 1024 can never exceed 1024 * 3 bytes; only
		// encode when the cheap bound cannot decide.
		if (
			(reason as string).length * 3 > MAX_CLOSE_REASON_BYTES &&
			closeReasonEncoder.encode(reason as string).length >
				MAX_CLOSE_REASON_BYTES
		)
			fail(`reason must be at most ${MAX_CLOSE_REASON_BYTES} UTF-8 bytes`);
	}
}

export function normalizeCloseInfo(
	info: CloseInfo | undefined,
	fallback?: CloseInfo,
): { code: number; reason: string } {
	return {
		code: info?.code ?? fallback?.code ?? 0,
		reason: info?.reason ?? fallback?.reason ?? "",
	};
}
