import { expect } from "bun:test";
import { WebTransportError } from "../../src/index.js";
import { withTimeout } from "../helpers/harness.js";
import { WAIT_MS } from "../helpers/session-end-writers.js";

export function expectSessionEnd(error: unknown) {
	expect(
		error,
		"peer operation must reject with WebTransportError",
	).toBeInstanceOf(WebTransportError);
	expect(error, "peer operation must report session termination").toMatchObject(
		{
			code: "E_SESSION_CLOSED",
			source: "session",
			streamErrorCode: null,
		},
	);
}

// Attempt every registered teardown even if an earlier one failed.
export async function finishSessionRig(cleanups: (() => unknown)[]) {
	const failures: unknown[] = [];
	for (const fn of cleanups.reverse()) {
		try {
			await withTimeout(Promise.resolve(fn()), WAIT_MS, "session rig cleanup");
		} catch (error) {
			failures.push(error);
		}
	}
	if (failures.length)
		throw new AggregateError(failures, "session rig cleanup failed");
}
