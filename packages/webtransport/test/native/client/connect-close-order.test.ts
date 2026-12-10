/**
 * The native addon reports a connect's result and its session's close on two
 * threadsafe functions with no order between them. A session the peer closed
 * right after it was established must hand its close pair to `closed` with
 * either order.
 */
import { describe, expect, it } from "bun:test";
import { __TESTING__ as INTERNAL_TESTING } from "../../../src/internal.js";
import { withTimeout } from "../../helpers/harness.js";

const CLOSE = { code: 401, reason: "nope" };

function fakeNative(order: "close-first" | "connect-first") {
	return {
		connect: (
			_url: string,
			_optsJson: string,
			onClosed: (events: unknown[]) => void,
			cb: (err: unknown, handleId?: string) => void,
		) => {
			const close = () =>
				onClosed([{ name: "session_closed", id: "h", ...CLOSE }]);
			if (order === "close-first") close();
			cb(null, "h");
			if (order === "connect-first") close();
		},
		takeClientSession: (id: string) => ({
			id,
			peerIp: "127.0.0.1",
			peerPort: 4433,
			close: () => {},
		}),
	};
}

describe("connect result and session close arriving in either order", () => {
	for (const order of ["close-first", "connect-first"] as const) {
		it(`${order}: connect resolves and closed carries the peer's pair`, async () => {
			const session = await withTimeout(
				INTERNAL_TESTING.connectWithNativeForTests(
					fakeNative(order) as never,
					"https://127.0.0.1:1",
					"{}",
					1000,
				),
				2000,
				"connect",
			);
			expect(await withTimeout(session.closed, 1000, "closed")).toEqual(CLOSE);
		});
	}
});
