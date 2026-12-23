import { expect, test } from "bun:test";
import type {
	NativeReadGroup,
	Sink,
} from "../../src/native/recv/read-group-diag.js";
import {
	launchFeeder,
	runReadGroupPump,
} from "../../src/native/recv/read-group-run.js";
import { nativeFailure } from "../helpers/native-failure.js";

function fixture(): NativeReadGroup {
	return {
		id: 42,
		async next() {
			return null;
		},
		prepare() {},
		grant() {},
		cancel() {},
		wake() {},
		close() {},
	};
}

test("failed feeder startup cancels only prepared unclaimed keys and retires the feeder", async () => {
	for (const stage of ["prepare", "feed", "reject", "code", "end"]) {
		const error = new Error(stage);
		const refused = nativeFailure("E_STREAM_RESET");
		const events: unknown[] = [];
		const feeding = new Set([9]);
		const group = fixture();
		group.prepare = (key, credit) => {
			events.push(["prepare", key, credit]);
			if (stage === "prepare") throw error;
		};
		group.cancel = (key) => events.push(["cancel", key]);
		const handle = {};
		launchFeeder({
			group,
			feeding,
			key: 7,
			handle,
			feed(id, key) {
				events.push(["feed", id, key, this === handle, feeding.has(key)]);
				if (stage === "feed") throw error;
				if (stage === "reject") return Promise.reject(error);
				return Promise.resolve(stage === "code" ? refused : null);
			},
			fail(err) {
				events.push(["fail", err, feeding.has(7)]);
			},
		});
		await Promise.resolve();
		const expected: unknown[] = [["prepare", 7, 1]];
		if (stage !== "prepare") expected.push(["feed", 42, 7, true, true]);
		if (stage === "feed") expected.push(["cancel", 7]);
		if (stage !== "end")
			expected.push(["fail", stage === "code" ? refused : error, false]);
		expect(events).toEqual(expected);
		expect([...feeding]).toEqual([9]);
	}
});

test("a queued read after owner release only notifies release and finishes the pump", async () => {
	const events: string[] = [];
	const sink: Sink = {
		key: 7,
		started: true,
		granted: 1,
		delivered: 0,
		wake: null,
		owner: {
			current: () => null,
			onEnd() {
				events.push("end");
			},
			onCancel() {
				events.push("cancel");
			},
			onError() {
				return events.push("error");
			},
		},
		controller: {
			desiredSize: 0,
			enqueue() {
				events.push("data");
			},
			close() {
				events.push("close");
			},
			error() {
				events.push("controller error");
			},
		},
	};
	let calls = 0;
	const group = fixture();
	group.next = async () => (++calls === 1 ? [7, Uint8Array.of(1)] : null);
	await runReadGroupPump({
		group,
		isActive: () => calls < 2,
		getSink: () => sink,
		onReleased: (key) => events.push("released " + key),
		onDetach() {
			events.push("detach");
			return sink;
		},
		onFail() {
			events.push("fail");
		},
		onDemand() {
			events.push("demand");
		},
		onDone() {
			events.push("done");
		},
	});
	expect(events).toEqual(["released 7", "done"]);
	expect(sink.delivered).toBe(0);
});
