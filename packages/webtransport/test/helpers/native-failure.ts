import type { NativeFailure } from "../../src/native/native-failure.js";

/**
 * A failure as the addon reports it, from its reason: `E_CODE`, or
 * `E_CODE: detail`.
 */
export function nativeFailure(
	reason: string,
	fields: Pick<NativeFailure, "streamErrorCode" | "noPeerCredit"> = {},
): NativeFailure {
	return Object.assign(new Error(reason), {
		code: reason.split(":", 1)[0] as string,
		...fields,
	});
}
