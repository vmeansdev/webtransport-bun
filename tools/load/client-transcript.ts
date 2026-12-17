import type { ClientSummary, OverloadEvidence } from "./distributed-scale.ts";

export type LoadShape = {
	url: string;
	sessions: number;
	duration: number;
	dg: number;
	st: number;
	maxErr: number;
	maxStreamErrors?: number;
	skipProbes: boolean;
	reader?: boolean;
};

function requireEvidence(
	condition: unknown,
	detail: string,
): asserts condition {
	if (!condition) throw Error(detail);
}

export function records(text: string) {
	return text === "" ? [] : text.replace(/\r?\n$/, "").split(/\r?\n/);
}

// The Rust client writes one ordered transcript after all producers join.
// Only selected single-reader sessions emit a line between config and summary.
export function readLoadTranscript(
	stdout: string,
	shape: LoadShape,
	refused = false,
	bandwidth?: { payload: number; maxDatagramErrors: number },
) {
	const lines = records(stdout);
	const marker = refused
		? "FAIL (errors present or no successful sessions)"
		: "PASS";
	requireEvidence(
		lines.at(-1) === `load-client: ${marker}`,
		"missing or duplicate PASS or expected refusal verdict",
	);
	const readers = shape.reader
		? lines.splice(2, Math.max(0, lines.length - 11))
		: [];
	requireEvidence(
		lines.length === 11 &&
			readers.every((line) => /^reader-final [^ ]+ [0-9]+$/.test(line)),
		"unexpected client output",
	);
	const {
		url,
		sessions,
		duration,
		dg,
		st,
		maxErr,
		maxStreamErrors = 0,
		skipProbes,
	} = shape;
	requireEvidence(
		lines[0] ===
			"load-client: arrival=uniform tick_hz=64 latency_stamp=false" &&
			lines[1] ===
				`load-client: mode=load url=${url} sessions=${sessions} duration=${duration}s datagrams/s=${dg} streams/s=${st} payload_bytes=${bandwidth?.payload ?? 0} hold_ms=1000 skip_probes=${skipProbes} budgets(session=${maxErr}, datagram=${bandwidth?.maxDatagramErrors ?? 0}, stream=${maxStreamErrors})`,
		"wrong client shape",
	);
	function counts(index: number, pattern: RegExp) {
		const match = pattern.exec(lines[index] ?? "");
		requireEvidence(match, `missing or invalid client counter at ${index + 1}`);
		return match.slice(1).map((text) => {
			const n = Number(text);
			requireEvidence(
				Number.isSafeInteger(n) && String(n) === text,
				"invalid client integer",
			);
			return n;
		});
	}
	const [ok = 0, err = 0] = counts(
		3,
		/^load-client: sessions ok=(\d+) err=(\d+)$/,
	);
	const [skipped = 0] = counts(4, /^load-client: skipped ticks=(\d+)$/);
	const [expired = 0, late = 0, lag = 0, submit = 0] = counts(
		5,
		/^load-client: clock expired=(\d+) late=(\d+) maxLagNs=(\d+) maxSubmitNs=(\d+)$/,
	);
	const [sent = 0, dgErr = 0] = counts(
		6,
		/^load-client: datagrams sent=(\d+) err=(\d+)$/,
	);
	const [received = 0, tx = 0, rx = 0] = counts(
		7,
		/^load-client: datagrams received=(\d+) bytes tx=(\d+) rx=(\d+)$/,
	);
	requireEvidence(
		dgErr <= (bandwidth?.maxDatagramErrors ?? 0) &&
			tx === sent * (bandwidth?.payload ?? 0),
		"datagram budget or byte count mismatch",
	);
	const [opened = 0, errors = 0] = counts(
		8,
		/^load-client: streams opened=(\d+) err=(\d+)$/,
	);
	const [load = 0] = counts(9, /^load-client: load streams opened=(\d+)$/);
	requireEvidence(
		ok + err === sessions && err <= maxErr && (refused ? ok === 0 : ok > 0),
		"client admission mismatch",
	);
	requireEvidence(errors <= maxStreamErrors, "client operation errors");
	const direct = !bandwidth && (dg >= 1000 || (dg >= 200 && st > 0));
	requireEvidence(
		expired <= skipped && (direct || !(expired || late || lag || submit)),
		"unexpected deadline clock",
	);
	requireEvidence(
		!refused || !(sent || received || opened || skipped || rx),
		"traffic after refusal",
	);
	const probes = [
		"datagram-echo",
		"uni-echo",
		"bidi-echo",
		"stream-reset",
		"stop-sending",
	];
	const expected = skipProbes ? 0 : ok;
	// In relaxed diagnostic campaigns failed stream probes consume the same
	// explicit stream budget as failed workload streams. Keep those distinct.
	const summary = lines[2] ?? "";
	const observed = JSON.parse(
		summary.slice("load-client: summary ".length),
	).observedOperationCounts;
	let missing = 0;
	const operationCounts = Object.fromEntries(
		probes.map((key, i) => {
			const n = observed?.[key];
			requireEvidence(
				Number.isSafeInteger(n) &&
					n >= 0 &&
					n <= expected &&
					(i !== 0 || n === expected),
				"invalid probe evidence",
			);
			missing += expected - n;
			return [key, n];
		}),
	);
	requireEvidence(
		missing <= errors &&
			opened >= load + 4 * expected - missing &&
			opened <= load + 4 * expected,
		"stream accounting mismatch",
	);
	requireEvidence(
		summary ===
			"load-client: summary " +
				JSON.stringify({
					mode: "load",
					requiredOperationClasses: probes,
					observedOperationCounts: operationCounts,
					observedReconnects: 0,
					datagramsReceived: received,
					datagramBytesSent: tx,
					datagramBytesReceived: rx,
				}),
		"inconsistent client summary",
	);
	return {
		ok,
		err,
		sent,
		tx,
		dgErr,
		opened,
		errors,
		load,
		received,
		rx,
		skipped,
		expired,
		late,
		lag,
		submit,
		readers,
		missing,
	};
}

export function clientComplete(
	c: Pick<
		ClientSummary,
		| "exitSignal"
		| "timedOut"
		| "forceKilled"
		| "stdoutDrainTimedOut"
		| "stderrDrainTimedOut"
	>,
) {
	return (
		c.exitSignal === null &&
		c.timedOut === false &&
		c.forceKilled === false &&
		c.stdoutDrainTimedOut === false &&
		c.stderrDrainTimedOut === false
	);
}

// One accepted per-session diagnostic stderr line: a stream probe or
// workload failure only. A join-failure line never qualifies even when a
// diagnostics snapshot is appended to it, so the snapshot can never be
// mistaken for accepted evidence.
export function acceptedClientDiagnostic(s: string) {
	return (
		/^load-client: stream (probe|workload) failed: .+$/.test(s) &&
		!/panic|incomplete tasks/i.test(s)
	);
}

export function checkPrimary(c: ClientSummary, shape: LoadShape) {
	requireEvidence(
		clientComplete(c) && c.exitCode === 0,
		"primary process incomplete",
	);
	const t = readLoadTranscript(c.stdout ?? "", shape);
	const diagnostics = records(c.stderr);
	requireEvidence(
		diagnostics.length === t.errors &&
			diagnostics.every(acceptedClientDiagnostic) &&
			diagnostics.filter((s) =>
				s.startsWith("load-client: stream probe failed: "),
			).length === t.missing,
		"primary diagnostics mismatch",
	);
	requireEvidence(
		t.ok === c.okSessions &&
			t.err === c.sessionErrors &&
			t.sent === c.datagramsSent &&
			t.opened === c.streamsOpened &&
			t.load === c.loadStreamsOpened &&
			t.errors === c.streamErrors &&
			c.datagramErrors === 0 &&
			t.skipped === c.skippedTicks &&
			t.expired === c.expiredTicks &&
			t.late === c.lateSends &&
			t.lag === c.maxScheduleLagNs &&
			t.submit === c.maxSubmissionNs,
		"primary transcript mismatch",
	);
}

export type OverloadPlan = {
	clientIndex: number;
	serverPort: number;
	requestedSessions: number;
	url: string;
	duration: number;
};

// An all-refused load-client deliberately exits 1 because ok == 0. No other
// nonzero exit is valid. Historical artifacts do not contain raw stdout.
export function overloadClientFailures(
	clients: ClientSummary[],
	plans: OverloadPlan[],
	e: OverloadEvidence,
) {
	const failures: string[] = [];
	if (
		!Array.isArray(clients) ||
		!plans.length ||
		clients.length !== plans.length
	)
		return ["overload client inventory"];
	let limit = 0,
		rate = 0;
	for (const [i, p] of plans.entries()) {
		const c = clients[i];
		const n = p.requestedSessions;
		if (
			!c ||
			c.clientIndex !== p.clientIndex ||
			c.serverPort !== p.serverPort ||
			c.requestedSessions !== n ||
			!Number.isSafeInteger(n) ||
			n <= 0 ||
			c.okSessions !== 0 ||
			c.successRate !== 0 ||
			c.sessionErrors !== n ||
			c.exitCode !== 1 ||
			!clientComplete(c) ||
			[
				c.datagramsSent,
				c.datagramErrors,
				c.streamsOpened,
				c.loadStreamsOpened,
				c.streamErrors,
				c.skippedTicks,
				c.expiredTicks,
				c.lateSends,
				c.maxScheduleLagNs,
				c.maxSubmissionNs,
			].some((v) => v !== 0)
		) {
			failures.push(`overload client ${p.clientIndex} incomplete`);
			continue;
		}
		const refusals = typeof c.stderr === "string" ? records(c.stderr) : [];
		if (refusals.length !== n)
			failures.push(`overload client ${p.clientIndex} refusal count`);
		for (const line of refusals) {
			if (
				line ===
				"load-client: session connect failed: server rejected WebTransport session request"
			)
				rate++;
			else if (
				line ===
					"load-client: session connect failed: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)" ||
				line ===
					"load-client: session refused after CONNECT accept: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)"
			)
				limit++;
			else
				failures.push(`overload client ${p.clientIndex} unexplained refusal`);
		}
		if (typeof c.stdout !== "string")
			failures.push(`overload client ${p.clientIndex} missing transcript`);
		else
			try {
				readLoadTranscript(
					c.stdout,
					{
						url: p.url,
						sessions: n,
						duration: p.duration,
						dg: 0,
						st: 0,
						maxErr: n,
						skipProbes: true,
					},
					true,
				);
			} catch (error) {
				failures.push(
					`overload client ${p.clientIndex} transcript: ${String(error)}`,
				);
			}
	}
	if (
		limit !== e.limitExceededDelta ||
		rate !== e.rateLimitedDelta ||
		limit + rate !== e.admissionShedCount ||
		limit + rate !== e.rejectedSessions ||
		e.acceptedSessions !== 0 ||
		e.attemptedSessions !==
			plans.reduce((n, p) => n + p.requestedSessions, 0) ||
		e.attemptedSessions !== e.rejectedSessions
	)
		failures.push("overload refusal accounting mismatch");
	return failures;
}
