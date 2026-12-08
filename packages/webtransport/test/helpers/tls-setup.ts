import { connect } from "../../src/index.js";
import { generateCertForNames, generateLocalhostCert } from "./certs.js";

export function createLocalhostCertFixture() {
	const generatedCert = generateLocalhostCert();
	process.once("exit", () => {
		generatedCert?.cleanup();
	});
	return { generatedCert };
}

export function createSniCertFixtures() {
	const generatedWildcardDefaultCert = generateCertForNames([
		"default.test",
		"127.0.0.1",
	]);
	const generatedWildcardCert = generateCertForNames(["*.example.test"]);
	const generatedWildcardExactCert = generateCertForNames(["api.example.test"]);

	process.once("exit", () => {
		generatedWildcardDefaultCert?.cleanup();
		generatedWildcardCert?.cleanup();
		generatedWildcardExactCert?.cleanup();
	});

	return {
		generatedWildcardDefaultCert,
		generatedWildcardCert,
		generatedWildcardExactCert,
	};
}

export async function connectWithRetry(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 6000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		try {
			return await connect(url, opts);
		} catch (err) {
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}
