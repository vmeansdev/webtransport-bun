/**
 * Server close and the session operations settle their promises through
 * promise_napi rather than a napi-rs `async fn` or `spawn_future`. The
 * diagnostic probe settles such a promise every way they can: it resolves to
 * undefined or to the value its task returned, rejects with the same error
 * shape an `async fn` method rejects with (`code: "GenericFailure"`, which
 * callers may read), rejects with E_INTERNAL rather than hangs when its
 * settler is dropped unsettled, and rejects rather than throws when it fails
 * before returning.
 */
import { describe, expect, it } from "bun:test";
import { createServer } from "../../../src/index.js";
import { getNativeOrThrow } from "../../../src/native/addon.js";
import type { NativeServerHandle } from "../../../src/native/addon-types.js";
import { withTimeout } from "../../helpers/harness.js";

type Mode =
	| "resolve"
	| "reject"
	| "unsettled"
	| "reject-now"
	| "value"
	| "value-panics";

function probe(mode: Mode): Promise<string | undefined> {
	const run = getNativeOrThrow().nativePromiseProbe;
	if (!run) throw new Error("this addon has no nativePromiseProbe");
	return run(mode);
}

async function rejection(promise: Promise<unknown>, label: string) {
	const outcome = await withTimeout(
		promise.then(
			(value) => ({ value }),
			(error: unknown) => ({ error }),
		),
		3000,
		label,
	);
	if (!("error" in outcome)) throw new Error(`${label}: resolved`);
	return outcome.error as Error & { code?: unknown };
}

/** What a napi-rs async fn rejects with: a rotation given a bad key, read
 * at the native boundary before the facade maps it. */
async function asyncFnRejection() {
	const proto = getNativeOrThrow().ServerHandle.prototype;
	const original = proto.updateCert;
	let raw: Promise<void> | undefined;
	proto.updateCert = function (
		this: NativeServerHandle,
		cert: string,
		key: string,
	) {
		raw = original.call(this, cert, key);
		return raw;
	};
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	try {
		await server
			.updateCert({ certPem: "not a cert", keyPem: "not a key" })
			.catch(() => {});
	} finally {
		proto.updateCert = original;
		await withTimeout(server.close(), 5000, "server closes");
	}
	if (!raw) throw new Error("updateCert never reached the addon");
	return rejection(raw, "updateCert rejects");
}

describe("a promise settled as server close settles its own", () => {
	it("resolves to undefined from a runtime thread", async () => {
		expect(await withTimeout(probe("resolve"), 3000, "resolves")).toBe(
			undefined,
		);
	});

	it("rejects with the error an async fn method rejects with", async () => {
		const error = await rejection(probe("reject"), "rejects");
		expect(error).toBeInstanceOf(Error);
		expect(error.message).toBe("E_INTERNAL: promise probe rejected");
		expect(error.code).toBe("GenericFailure");
		const asyncFn = await asyncFnRejection();
		expect(error.code).toBe(asyncFn.code);
		expect(error.constructor).toBe(asyncFn.constructor);
	});

	it("rejects when its settler is dropped unsettled", async () => {
		const error = await rejection(probe("unsettled"), "unsettled rejects");
		expect(error.message).toBe("E_INTERNAL: promise probe ended unsettled");
		expect(error.code).toBe("GenericFailure");
	});

	it("rejects rather than throws when it fails before returning", async () => {
		let promise: Promise<string | undefined> | undefined;
		expect(() => {
			promise = probe("reject-now");
		}).not.toThrow();
		const error = await rejection(
			promise ?? Promise.resolve(),
			"reject-now rejects",
		);
		expect(error.message).toBe("E_INTERNAL: promise probe rejected");
		expect(error.code).toBe("GenericFailure");
	});
});

describe("a promise settled as a session operation settles its own", () => {
	it("resolves to the value its task returned, made on the JS thread", async () => {
		expect(await withTimeout(probe("value"), 3000, "resolves")).toBe(
			"probe value",
		);
	});

	it("rejects with E_INTERNAL when its task unwinds before settling", async () => {
		const error = await rejection(probe("value-panics"), "unwound rejects");
		expect(error).toBeInstanceOf(Error);
		expect(error.message).toBe("E_INTERNAL: promise probe ended unsettled");
		expect(error.code).toBe("GenericFailure");
	});
});
