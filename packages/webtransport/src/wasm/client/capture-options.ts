import {
	assertOptionsContainer,
	isPlainOptionsObject,
} from "../../shared/options/options.js";
import { SERVER_CERTIFICATE_HASH_KEYS } from "../../shared/options/server-certificate-hashes.js";
import { WASM_LIMITS_OPTION_KEYS } from "../options-defaults.js";
import type { WasmConnectOptions } from "./connect-options.js";
// Keep unknown enumerable keys for validation and recognized hidden controls.
// Define own properties so an input named __proto__ cannot change the prototype.
export function captureFields<T extends object>(
	input: T,
	keys: readonly string[],
	kind?: "wasm",
): T {
	const names = new Set(Object.keys(input));
	for (const key of keys) if (Object.hasOwn(input, key)) names.add(key);
	return Object.fromEntries(
		Array.from(names, (key) => [
			key,
			key === "kind" && kind ? kind : Reflect.get(input, key),
		]),
	) as T;
}

export function captureWasmConnectOptions(
	input: WasmConnectOptions,
	keys: readonly string[],
): WasmConnectOptions {
	assertOptionsContainer(input);
	const opts = captureFields(input, keys);
	if (isPlainOptionsObject(opts.limits))
		opts.limits = captureFields(opts.limits, WASM_LIMITS_OPTION_KEYS);
	const hashes = opts.serverCertificateHashes;
	if (Array.isArray(hashes))
		opts.serverCertificateHashes = Array.from(hashes, (entry) =>
			isPlainOptionsObject(entry)
				? captureFields(entry, SERVER_CERTIFICATE_HASH_KEYS)
				: entry,
		);
	return opts;
}
