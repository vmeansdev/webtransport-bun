import { expect, test } from "bun:test";
import { readLoadTranscript } from "./client-transcript.ts";
import {
	capture,
	evaluate,
	parseClient,
	payload,
	profiles,
} from "./load-profiles-addon.ts";

function requiredProfile(key: "contention" | "flood") {
	const profile = profiles.find((x) => x[key]);
	if (!profile) throw new Error(`missing ${key} profile`);
	return profile;
}
const p = requiredProfile("contention");
const rows = Array.from({ length: 4 }, (_, i) => ({
	id: String(i),
	dg: 480,
	uni: 60,
	bidi: 60,
	liveMs: 8250,
}));
const url = "https://127.0.0.1:4433";
const summary = {
	mode: "load",
	requiredOperationClasses: [
		"datagram-echo",
		"uni-echo",
		"bidi-echo",
		"stream-reset",
		"stop-sending",
	],

	observedOperationCounts: {
		"datagram-echo": 0,
		"uni-echo": 0,
		"bidi-echo": 0,
		"stream-reset": 0,
		"stop-sending": 0,
	},
	observedReconnects: 0,
	datagramsReceived: 0,
	datagramBytesSent: 0,
	datagramBytesReceived: 0,
};
const valid = {
	code: 0,
	stdout: `load-client: arrival=uniform tick_hz=64 latency_stamp=false
load-client: mode=load url=https://127.0.0.1:4433 sessions=12 duration=8s datagrams/s=60 streams/s=15 payload_bytes=0 hold_ms=1000 skip_probes=true budgets(session=8, datagram=0, stream=0)
load-client: summary ${JSON.stringify(summary)}
load-client: sessions ok=4 err=8
load-client: skipped ticks=0
load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0
load-client: datagrams sent=1920 err=0
load-client: datagrams received=0 bytes tx=0 rx=0
load-client: streams opened=480 err=0
load-client: load streams opened=480
load-client: PASS`,
	stderr:
		"load-client: session connect failed: server rejected WebTransport session request\n".repeat(
			8,
		),
};
const m = {
	datagramsIn: 1920,
	datagramsDroppedRateLimited: 0,
	rateLimitedCount: 8,
	limitExceededCount: 0,
	datagramsDropped: 0,
	sessionsClosedOther: 4,
	sessionsActive: 0,
	streamsActive: 0,
	handshakesInFlight: 0,
	queuedBytesGlobal: 0,
	sessionTasksActive: 0,
	streamTasksActive: 0,
	nativeSessionRegistryEntries: 0,
	nativeTrackedTasks: 0,
	nativeAsyncOpsPending: 0,
	nativeRateLimitEntries: 0,
	sessionsClosedByIdle: 0,
	sessionsClosedByReap: 0,
	nativeBidiHandlesLive: 0,
	nativeUniRecvHandlesLive: 0,
	nativeUniSendHandlesLive: 0,
	streamsAbandoned: 0,
};
const c = parseClient(valid, p, url);

test("exit zero cannot certify missing or inconsistent load", () => {
	expect(c).toEqual({
		ok: 4,
		err: 8,
		dg: 1920,
		st: 480,
		dgAttempts: 1920,
		stAttempts: 480,
	});
	expect(
		() => parseClient({ code: 0, stdout: "", stderr: "" }, p, url),
		"A04 requires traffic evidence",
	).toThrow("missing or duplicate PASS");
	for (const change of [
		{ code: 101 },
		{ stderr: "" },
		{ stderr: `${valid.stderr}panic!` },
		{ stderr: `${valid.stderr}DNS failure` },
		{ stdout: `${valid.stdout}\n${valid.stdout}` },
		{ stdout: valid.stdout.replace("sent=1920 err=0", "sent=1920 err=1") },
		{ stdout: valid.stdout.replace("opened=480", "opened=0") },
		{ stdout: valid.stdout.replace("skip_probes=true", "skip_probes=false") },
		{ stdout: valid.stdout.replace('"uni-echo":0', '"uni-echo":1') },
	])
		expect(() => parseClient({ ...valid, ...change }, p, url)).toThrow();
});

test("contention distinguishes scheduling, admissions, delivery, starvation and teardown", () => {
	const report = evaluate(p, c, rows, m, new Set());
	expect(report.dg).toMatchObject({
		scheduled: 5760,
		eligible: 1920,
		delivered: 1920,
		jain: 1,
		submittedDelivery: 1,
	});
	expect(report.st).toMatchObject({
		scheduled: 1440,
		eligible: 480,
		delivered: 480,
		jain: 1,
	});
	const skew = rows.map((r, i) => ({
		...r,
		dg: i === 0 ? 0 : i === 1 ? 960 : 480,
	}));
	expect(
		() => evaluate(p, c, skew, m, new Set()),
		"A04 detects hidden starvation",
	).toThrow("starved or short session");
	expect(() =>
		evaluate(
			p,
			c,
			rows.map((r) => ({ ...r, liveMs: 7999 })),
			m,
			new Set(),
		),
	).toThrow("short session");
	expect(() =>
		evaluate(
			p,
			c,
			rows.map((r) => ({ ...r, id: "duplicate" })),
			m,
			new Set(),
		),
	).toThrow("session accounting");
	for (const change of [
		{ rateLimitedCount: 7 },
		{ rateLimitedCount: 9 },
		{ queuedBytesGlobal: 1 },
		{ streamsActive: 1 },
		{ nativeSessionRegistryEntries: 1 },
		{ sessionsActive: 1 },
		{ datagramsDroppedRateLimited: -1 },
		{ nativeTrackedTasks: undefined },
	])
		expect(() =>
			evaluate(p, c, rows, { ...m, ...change }, new Set()),
		).toThrow();
});
test("the 95 percent boundary applies independently to offers and delivery", () => {
	function check(sent: number, received: number) {
		return evaluate(
			p,
			{ ...c, dg: sent, dgAttempts: sent },
			rows.map((r, i) => ({ ...r, dg: i === 0 ? received - 1440 : 480 })),
			{ ...m, datagramsIn: received },
			new Set(),
		);
	}
	expect(check(1824, 1824).dg.submitted).toBe(1824);
	expect(() => check(1823, 1823), "A04 rejects client underdrive").toThrow(
		"eligible underdrive",
	);
	expect(check(1920, 1824).dg.delivered).toBe(1824);
	expect(() => check(1920, 1823), "A04 rejects downstream loss").toThrow(
		"delivery shortfall",
	);
	expect(() => check(1920, 1921)).toThrow("excess");
});
test("only datagram flood may account for positive rate drops", () => {
	const flood = requiredProfile("flood");
	const peers = Array.from({ length: 8 }, (_, i) => ({
		id: String(i),
		dg: 3000,
		uni: 10,
		bidi: 10,
		liveMs: 10250,
	}));
	const sent = {
		ok: 8,
		err: 0,
		dg: 40000,
		dgAttempts: 40000,
		st: 160,
		stAttempts: 160,
	};
	const gauges = {
		...m,
		sessionsClosedOther: 8,
		datagramsIn: 40000,
		datagramsDropped: 16000,
		datagramsDroppedRateLimited: 16000,
		rateLimitedCount: 16000,
	};
	expect(
		evaluate(flood, sent, peers, gauges, new Set()).dg.submittedDelivery,
	).toBe(0.6);
	expect(() =>
		evaluate(
			flood,
			sent,
			peers,
			{ ...gauges, rateLimitedCount: 15999 },
			new Set(),
		),
	).toThrow("policy mismatch");
	expect(() =>
		evaluate({ ...flood, flood: false }, sent, peers, gauges, new Set()),
	).toThrow("policy mismatch");
});
test("integrity requires exact unique messages and all reliable FINs", () => {
	const ids = new Set<number>();
	payload(ids, "uni", Buffer.from("load:uni:1"));
	expect(ids.has(1)).toBe(true);
	for (const invalid of [
		"load:uni:1",
		"load:bidi:2",
		"load:uni:2x",
		"load:uni:02",
		"load:uni:2\n",
	])
		expect(() => payload(ids, "uni", Buffer.from(invalid))).toThrow(
			"invalid or duplicate payload",
		);
	const all = new Set(Array.from({ length: 2400 }, (_, i) => i + 1));
	expect(
		evaluate({ ...p, integrity: true }, c, rows, m, all).completedWithFin,
	).toBe(480);
	expect(
		() =>
			evaluate(
				{ ...p, integrity: true },
				c,
				rows.map((r) => ({ ...r, uni: 59 })),
				m,
				all,
			),
		"A04 requires completed FIN",
	).toThrow("missing payload or FIN");
});
test("client pipes drain concurrently and hung client fails", async () => {
	const output = await capture(
		[
			process.execPath,
			"-e",
			'process.stdout.write("a".repeat(262144));process.stderr.write("b".repeat(262144))',
		],
		3000,
	);
	expect(output.stdout.length).toBe(262144);
	expect(output.stderr.length).toBe(262144);
	expect(output.stdout === "a".repeat(262144), "intact stdout").toBe(true);
	expect(output.stderr === "b".repeat(262144), "intact stderr").toBe(true);
	await expect(
		capture([process.execPath, "-e", "setInterval(()=>{},1000)"], 150),
	).rejects.toThrow("client and pipes deadline");
}, 8000);

test("an exited client cannot pass while a helper still owns its pipes", async () => {
	// The helper exits independently even if the gate is broken.
	const script = `const helper = Bun.spawn([process.execPath, "-e", "setTimeout(()=>{},1600)"], {stdout:"inherit", stderr:"inherit"});
 helper.unref();
 process.exit(0);`;
	await expect(capture([process.execPath, "-e", script], 300)).rejects.toThrow(
		"client and pipes deadline",
	);
}, 6000);

test("A04 binds the complete client transcript to the serving endpoint", () => {
	const parse = (stdout: string, stderr = valid.stderr) =>
		parseClient({ ...valid, stdout, stderr }, p, url);
	expect(parse(valid.stdout + "\n").dg).toBe(1920);
	expect(
		() => parse(valid.stdout.replace(url, "https://127.0.0.1:4434")),
		"A04 rejects wrong endpoint",
	).toThrow("wrong client shape");
	expect(
		() =>
			parse(
				valid.stdout.replace(
					"load-client: PASS",
					"unrecognized diagnostic\nload-client: PASS",
				),
			),
		"A04 rejects unclaimed stdout",
	).toThrow("unexpected client output");
	expect(
		() => parse(valid.stdout.replace(',"datagramBytesReceived":0', "")),
		"A04 rejects partial summary",
	).toThrow("inconsistent client summary");
	expect(() =>
		parse(
			valid.stdout.replace(
				'"datagramBytesSent":0',
				'"datagramBytesSent":1,"datagramBytesSent":0',
			),
		),
	).toThrow("inconsistent client summary");
	const timed = valid.stdout.replace("late=0", "late=1");
	expect(parse(timed).dg).toBe(1920);
	const datagramsOnly = timed
		.replace("streams/s=15", "streams/s=0")
		.replaceAll("streams opened=480", "streams opened=0");
	const shape = {
		url,
		sessions: 12,
		duration: 8,
		dg: 60,
		st: 0,
		maxErr: 8,
		skipProbes: true,
	};
	expect(() =>
		readLoadTranscript(datagramsOnly.replace("late=1", "late=0"), shape),
	).not.toThrow();
	expect(
		() => readLoadTranscript(datagramsOnly, shape),
		"A04 inactive clock",
	).toThrow("unexpected deadline clock");
	expect(() =>
		parse(
			valid.stdout.replace("skipped ticks=0", "skipped ticks=9007199254740992"),
		),
	).toThrow("invalid client integer");
	expect(
		() =>
			parse(
				valid.stdout,
				valid.stderr.replace(
					"server rejected WebTransport session request",
					"DNS lookup failed",
				),
			),
		"A04 rejects wrong refusal class",
	).toThrow("unattributed refusal");
});
