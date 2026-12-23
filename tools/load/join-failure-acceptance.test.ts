import { describe, expect, it } from "bun:test";
import { acceptedClientDiagnostic, records } from "./client-transcript.ts";

// The failed-join string the load client returns after the deadline
// driver finished and cleanup ran, with the bounded opt-in submission
// snapshot appended (stderr only). It must stay a single stderr record
// and must never read as an accepted per-session diagnostic, so a
// diagnostics run can never be promoted into accepted campaign evidence.
const joinFailure =
	"load-client: incomplete tasks: overdue=0 panicked=0 cancelled=1 pending=2 | " +
	"cleanup: load-client: deadline finish failed: load clock panicked | " +
	"submitDiag sent=0 datagramOk=0 probesSubmitted=unknown datagramsErr=0 streamsErr=0 " +
	"streamsOpened=0 loadStreams=0 skipped=0 expired=0 outstanding=unknown " +
	"nontransactional=1 pending=unstable maxLagNs=0 maxSubmitNs=0";

describe("failed-join acceptance refusal", () => {
	it("keeps the snapshot-appended join failure as one stderr record", () => {
		expect(records(joinFailure + "\n")).toEqual([joinFailure]);
	});
	it("refuses the snapshot-appended join failure as an accepted diagnostic", () => {
		expect(acceptedClientDiagnostic(joinFailure)).toBe(false);
	});
	it("refuses a snapshot-bearing line even without the primary marker", () => {
		expect(acceptedClientDiagnostic("submitDiag sent=0 maxSubmitNs=0")).toBe(
			false,
		);
	});
	it("still accepts ordinary probe and workload failure diagnostics", () => {
		expect(
			acceptedClientDiagnostic(
				"load-client: stream probe failed: E_STREAM_RESET",
			),
		).toBe(true);
		expect(
			acceptedClientDiagnostic(
				"load-client: stream workload failed: E_SESSION_CLOSED",
			),
		).toBe(true);
	});
});
