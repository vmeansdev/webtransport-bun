import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";

/** Generate a test CA and a short-lived P-256 leaf with the development module. */
export function generateTestCaChain(wasm: WasmModule, commonName: string) {
	const ffi = wasm as WasmModule & {
		wt_generate_ca_signed_cert_for_test(
			name: string,
			days: number,
			notBefore: number,
		): string;
	};
	const chain = JSON.parse(
		ffi.wt_generate_ca_signed_cert_for_test(
			commonName,
			14,
			Math.floor(Date.now() / 1000) - 3600,
		),
	) as {
		certPem: string;
		keyPem: string;
		caPem: string;
		error?: string;
	};
	if (chain.error) throw new Error(chain.error);
	return chain;
}
