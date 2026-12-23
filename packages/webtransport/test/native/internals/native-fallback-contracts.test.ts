import { expect, spyOn, test } from "bun:test";
import { fileURLToPath } from "node:url";
import { unsupportedPlatformMessage } from "../../../src/native/native-loader.js";
import { createServerCloseContract } from "../../../src/native/server/server-close.js";
import { streamError } from "../../../src/native/streams/stream-common.js";
import { nativeFailure } from "../../helpers/native-failure.js";

test("unsupported platform diagnostics include the detected libc only when known", () => {
	expect(
		unsupportedPlatformMessage("linux", "arm", "musl", "reason"),
	).toContain("linux-arm (musl): reason");
	expect(unsupportedPlatformMessage("linux", "arm", null, "reason")).toContain(
		"linux-arm: reason",
	);
});

test("stream errors retain a native failure as the cause but never install an arbitrary string as the cause", () => {
	const error = nativeFailure("E_STREAM_RESET: reset");
	expect(streamError(error).cause).toBe(error);
	expect(streamError("E_STREAM_RESET").cause).toEqual({
		code: "E_STREAM_RESET",
	});
});

test("a completed callback drain cancels its own outstanding deadline", async () => {
	const close = createServerCloseContract({
		closeNative: async () => {},
		resolveOwnedSessions: () => {},
		pendingOnSessionCallbacks: () => 1,
		awaitOnSessionDrain: async () => {},
		drainTimeoutMs: 4321,
	});
	const arm = spyOn(globalThis, "setTimeout");
	const cancel = spyOn(globalThis, "clearTimeout");
	try {
		await close();
		const index = arm.mock.calls.findIndex((args) => args[1] === 4321);
		expect(index).toBeGreaterThanOrEqual(0);
		const timer = arm.mock.results[index]?.value;
		expect(timer).toBeDefined();
		expect(cancel).toHaveBeenCalledWith(timer);
	} finally {
		arm.mockRestore();
		cancel.mockRestore();
	}
});

// The knob and group factory are process-global. Keep the harness separate
// from other suites that have already loaded the native addon.
for (const enabled of [false, true])
	test(`incoming readable direct fallback accounting with group enabled=${enabled}`, () => {
		const modulePath = new URL(
			"../../../src/native/recv/read-group.ts",
			import.meta.url,
		).href;
		const harness = new URL("../../helpers/harness.ts", import.meta.url).href;
		const run = Bun.spawnSync(
			[
				process.execPath,
				"--eval",
				`
 const {configureReadGroup,createIncomingReadable,readGroupStateSnapshot}=await import(${JSON.stringify(modulePath)});
 const {readWithTimeout}=await import(${JSON.stringify(harness)});
 const owner={current:()=>null,onEnd(){},onError:e=>e,onCancel(){}};
 const fallback=()=>readGroupStateSnapshot().directFallbacks;
 const values=[];
 for (const factory of [null,()=>{throw new Error("no feeder available");}]) {
 configureReadGroup(factory);
 const reader=createIncomingReadable({},owner).getReader();
 values.push((await readWithTimeout(reader,1000,"fallback EOF")).done,fallback());
 }
 console.log(JSON.stringify(values));
 `,
			],
			{
				env: {
					...process.env,
					WEBTRANSPORT_STREAM_READ_GROUP: enabled ? "1" : "0",
				},
				timeout: 3000,
			},
		);
		expect(run.exitCode, run.stderr.toString()).toBe(0);
		expect(JSON.parse(run.stdout.toString())).toEqual([
			true,
			0,
			true,
			enabled ? 1 : 0,
		]);
	});

test("dedicated receive runtime delivers stream responses and session events without spurious failures", () => {
	const fixture = new URL(
		"../../helpers/native-response-paths.ts",
		import.meta.url,
	);
	const run = Bun.spawnSync([process.execPath, fileURLToPath(fixture)], {
		env: {
			...process.env,
			WEBTRANSPORT_NATIVE_SERVER_RECV_RUNTIME: "dedicated",
		},
		timeout: 12000,
	});
	expect(run.exitCode, run.stderr.toString()).toBe(0);
	expect(run.stdout.toString()).toContain(
		"accepted both, refused both, session closed",
	);
	expect(run.stderr.toString()).not.toMatch(
		/client (?:open|accept)_(?:uni|bidi) response channel delivery failed|session(?: accepted| closed)? event dropped/,
	);
}, 15000);
