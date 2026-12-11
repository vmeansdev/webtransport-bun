/**
 * A write that is waiting on flow control when its session ends rejects with
 * E_SESSION_CLOSED, on every client × server pair, bidi and uni, client-side
 * and server-side writers, W3C writers and native Node streams alike, for each
 * way a session ends. A later write fails the same way, and no raw internal
 * code (WT_SESSION_GONE, 386759528) leaks into a message or streamErrorCode.
 * Until 1.0.0 a native writer reported E_STREAM_RESET here, or E_STOP_SENDING
 * with code 386759528 against a wasm peer.
 *
 * This file runs the cases against a wasm server (root or `/portable`);
 * blocked-write-session-end-native-server.test.ts runs the native ones.
 */
import { describe, test } from "bun:test";
import { caseName, cases, runCase } from "../helpers/blocked-write-cases.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

describe.skipIf(!wasmAvailable)(
	"a write blocked on flow control when its session ends",
	() => {
		for (const c of cases.filter((c) => c.server === "wasm"))
			test(caseName(c), () => runCase(c), 30_000);
	},
);
