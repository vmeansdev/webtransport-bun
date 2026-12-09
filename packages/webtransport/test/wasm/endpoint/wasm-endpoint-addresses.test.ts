import { describe, expect, test } from "bun:test";
import { E_INVALID_ARGUMENT, WebTransportError } from "../../../src/index.js";
import { createWasmServer } from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

// The engine parses the addresses, so this needs the built package.
describe.skipIf(!wasmAvailable)("createWasmServer positional addresses", () => {
	test("an addr or peerAddr that is not a socket address is E_INVALID_ARGUMENT", async () => {
		const wasm = await loadWasmModule();
		const relay = new InMemoryRelay();
		for (const [addr, peerAddr] of [
			["localhost:443", "127.0.0.1:0"],
			["0.0.0.0:443", "nope"],
			["0.0.0.0", "127.0.0.1:0"],
		]) {
			let caught: unknown;
			try {
				createWasmServer(wasm, relay.a, () => {}, addr, peerAddr);
			} catch (error) {
				caught = error;
			}
			expect(caught).toBeInstanceOf(WebTransportError);
			const error = caught as WebTransportError;
			expect(error.code).toBe(E_INVALID_ARGUMENT);
			expect(error.message).toBe(
				`E_INVALID_ARGUMENT: addr and peerAddr must be socket addresses such as "127.0.0.1:4433" or "[::1]:4433", got "${addr}" and "${peerAddr}"`,
			);
		}
	});
});
