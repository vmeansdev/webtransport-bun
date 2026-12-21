import { expect, test } from "bun:test";
import {
	bandwidthInteger,
	bandwidthRates,
	bandwidthReceiver,
	bandwidthResult,
	buildBandwidthClient,
	collectBandwidth,
} from "./bench-bandwidth-proof.ts";
import { boundedBench } from "./bench-lifecycle.ts";
import { readLoadTranscript } from "./client-transcript.ts";

const url = "https://127.0.0.1:4333";
const output = `load-client: arrival=uniform tick_hz=64 latency_stamp=false
load-client: mode=load url=https://127.0.0.1:4333 sessions=2 duration=1s datagrams/s=4 streams/s=0 payload_bytes=100 hold_ms=1000 skip_probes=true budgets(session=2, datagram=1000000000, stream=1000000000)
load-client: summary {"mode":"load","requiredOperationClasses":["datagram-echo","uni-echo","bidi-echo","stream-reset","stop-sending"],"observedOperationCounts":{"datagram-echo":0,"uni-echo":0,"bidi-echo":0,"stream-reset":0,"stop-sending":0},"observedReconnects":0,"datagramsReceived":2,"datagramBytesSent":300,"datagramBytesReceived":200}
load-client: sessions ok=1 err=1
load-client: skipped ticks=0
load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0
load-client: datagrams sent=3 err=1
load-client: datagrams received=2 bytes tx=300 rx=200
load-client: streams opened=0 err=0
load-client: load streams opened=0
load-client: PASS`;
test("bandwidth requires a successful fresh build and all child output", async () => {
	const fake = (exitCode: number) => ({
		exitCode,
		signalCode: null,
		exited: Promise.resolve(exitCode),
		kill() {},
	});
	await expect(
		buildBandwidthClient(".", () => fake(0)),
	).resolves.toBeUndefined();
	await expect(
		buildBandwidthClient(".", () => fake(101)),
		"stale binary cannot rescue failed build",
	).rejects.toThrow("bandwidth build sender exited 101");
	let cancelled = false;
	const pipe = new ReadableStream<Uint8Array>({
		cancel() {
			cancelled = true;
		},
	});
	try {
		await expect(
			collectBandwidth(
				{ ...fake(0), stdout: new Response(output).body!, stderr: pipe },
				15,
				10,
				() => {},
			),
			"exit without pipe EOF",
		).rejects.toThrow("bandwidth step timed out");
		expect(cancelled, "cancel lingering pipe").toBe(true);
		expect(pipe.locked, "release reader lock").toBe(false);
	} finally {
		if (!pipe.locked) await pipe.cancel();
	}
	const client = (code: number) =>
		Bun.spawn(
			[
				process.execPath,
				"-e",
				`console.log(${JSON.stringify(output)}); console.error("step log");process.exit(${code})`,
			],
			{ stdout: "pipe", stderr: "pipe" },
		);
	let samples = 0;
	const success = await collectBandwidth(client(0), 2000, 500, () => {
		samples++;
	});
	expect(success.stdout).toBe(output + "\n");
	expect(success.stderr).toBe("step log\n");
	expect(samples, "retain final measurement").toBeGreaterThan(0);
	await expect(
		collectBandwidth(client(101), 2000, 500, () => {}),
		"nonzero despite successful sessions",
	).rejects.toThrow("bandwidth step sender exited 101");
});
test("bandwidth cross-checks bytes and budgets while retaining overload observations", () => {
	const read = (text: string) => bandwidthResult(text, url, 2, 1, 4, 100);
	expect(read(output)).toEqual({
		clientSent: 3,
		clientErr: 1,
		clientReceived: 2,
		clientBytesTx: 300,
		clientBytesRx: 200,
		sessionsOk: 1,
		sessionsErr: 1,
	});
	expect(
		() => read(output.replace("load-client: PASS", "")),
		"missing client verdict",
	).toThrow("PASS");
	expect(
		() => read(output.replace("sessions ok=1", "sessions ok=2")),
		"inconsistent sessions",
	).toThrow("admission mismatch");
	expect(
		() =>
			read(
				output.replace("tx=300", "tx=301").replace('Sent":300', 'Sent":301'),
			),
		"offered byte reconciliation",
	).toThrow("datagram budget or byte count");
	expect(
		() =>
			read(
				output
					.replace("rx=200", "rx=201")
					.replace('Received":200', 'Received":201'),
			),
		"delivery byte reconciliation",
	).toThrow("inconsistent bandwidth evidence");
	expect(
		() =>
			read(
				output
					.replace("received=2", "received=4")
					.replace("rx=200", "rx=400")
					.replace('Received":2,', 'Received":4,')
					.replace('Received":200', 'Received":400'),
			),
		"extra echoes",
	).toThrow("inconsistent bandwidth evidence");
	expect(
		() => read(output.replace("sent=3 err=1", "sent=3 err=1000000001")),
		"datagram budget exceeded",
	).toThrow("datagram budget or byte count");
	expect(
		() => read(output.replace("opened=0 err=0", "opened=0 err=1")),
		"unexpected stream traffic",
	).toThrow("inconsistent bandwidth evidence");
	const normal = output
		.replace("payload_bytes=100", "payload_bytes=0")
		.replace("datagram=1000000000, stream=1000000000", "datagram=0, stream=0")
		.replace("tx=300", "tx=0")
		.replace('Sent":300', 'Sent":0');
	const original = (text: string) =>
		readLoadTranscript(text, {
			url,
			sessions: 2,
			duration: 1,
			dg: 4,
			st: 0,
			maxErr: 2,
			skipProbes: true,
		});
	expect(() => original(normal), "default datagram budget").toThrow(
		"datagram budget or byte count",
	);
	const clean = normal.replace("sent=3 err=1", "sent=3 err=0");
	expect(original(clean).sent).toBe(3);
	expect(
		() => original(clean.replace("tx=0", "tx=1").replace('Sent":0', 'Sent":1')),
		"default zero byte accounting",
	).toThrow("datagram budget or byte count");
});
test("bandwidth receive-only never sends while echo records send outcomes", async () => {
	const first = Uint8Array.of(9, 8, 7);
	const last = Uint8Array.of(1);
	const attempts: Uint8Array[] = [];
	const session = {
		async *incomingDatagrams() {
			yield first;
			yield last;
		},
		async sendDatagram(packet: Uint8Array) {
			attempts.push(Uint8Array.from(packet));
			if (attempts.length === 2) throw Error("failed send");
		},
	};
	expect(bandwidthReceiver(undefined).echo, "default composite").toBe(true);
	expect(() => bandwidthReceiver("false"), "unknown mode").toThrow(
		"BENCH_ECHO",
	);
	const receive = bandwidthReceiver("0");
	expect(receive.echo, "explicit receive-only").toBe(false);
	receive.onSession(session);
	await boundedBench(receive.finish(), 500, "receive fixture");
	expect(attempts, "no receive-only reply").toEqual([]);
	expect(receive.counters, "ingress without echo").toEqual({
		serverRx: 2,
		serverRxBytes: 4,
		echoSent: 0,
		echoErr: 0,
	});
	expect(() => receive.verify(0)).not.toThrow();
	expect(() => receive.verify(1), "unexpected downstream traffic").toThrow(
		"unexpected echo",
	);
	const composite = bandwidthReceiver("1");
	expect(composite.echo, "explicit composite").toBe(true);
	composite.onSession(session);
	await boundedBench(composite.finish(), 500, "echo fixture");
	expect(attempts, "ordered echo payloads").toEqual([
		Uint8Array.of(9, 8, 7),
		Uint8Array.of(1),
	]);
	expect(composite.counters, "failed echo distinguished").toEqual({
		serverRx: 2,
		serverRxBytes: 4,
		echoSent: 1,
		echoErr: 1,
	});
	expect(() => composite.verify(1)).not.toThrow();
	const failed = bandwidthReceiver("0");
	failed.onSession({
		...session,
		async *incomingDatagrams() {
			yield first;
			throw Error("broken receive");
		},
	});
	await expect(
		boundedBench(failed.finish(), 500, "failed fixture"),
		"receiver errors stop publication",
	).rejects.toThrow("bandwidth receiver failed");
});

test("bandwidth ladder preserves every requested step or rejects the input", () => {
	expect(
		bandwidthRates(" 27,54, 27 "),
		"preserve repeated rates in order",
	).toEqual([27, 54, 27]);
	for (const token of [
		"",
		"0",
		"-1",
		"1.5",
		"3x",
		"1e3",
		"0x20",
		"9007199254740992",
	]) {
		expect(
			() => bandwidthInteger(token),
			"reject invalid parameter " + token,
		).toThrow("invalid bandwidth integer");
		expect(
			() => bandwidthRates("27," + token + ",54"),
			"never discard a malformed step",
		).toThrow("invalid bandwidth integer");
	}
});
