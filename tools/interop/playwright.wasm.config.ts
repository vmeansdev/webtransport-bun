import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "@playwright/test";

const __dirname = dirname(fileURLToPath(import.meta.url));

// One browser per run, chosen by WASM_INTEROP_BROWSER, so a run needs only that
// browser installed. Chromium is the default and the release-evidence browser.
const BROWSERS = ["chromium", "firefox", "webkit"] as const;
type Browser = (typeof BROWSERS)[number];
const requested = process.env.WASM_INTEROP_BROWSER ?? "chromium";
if (!(BROWSERS as readonly string[]).includes(requested)) {
	throw new Error(
		`WASM_INTEROP_BROWSER must be one of ${BROWSERS.join(", ")}, got "${requested}"`,
	);
}
const browserName = requested as Browser;

// Chromium needs flags to speak QUIC to a loopback origin with a self-signed
// certificate. Firefox and WebKit take the certificate from
// serverCertificateHashes alone.
const launchOptions =
	browserName === "chromium"
		? {
				// Cert is dynamic and pinned via serverCertificateHashes, so we do NOT
				// use --ignore-certificate-errors-spki-list here.
				args: [
					"--origin-to-force-quic-on=127.0.0.1:4435",
					"--ignore-certificate-errors",
					"--allow-insecure-localhost",
					"--webtransport-developer-mode",
				],
			}
		: {};

export default defineConfig({
	testDir: "./tests-wasm",
	timeout: 30_000,
	retries: 0,
	reporter:
		process.env.INTEROP_EVIDENCE === "1"
			? [
					["list"],
					["json", { outputFile: "interop-evidence-wasm.json" }],
					[
						"./evidence-sanitizer.ts",
						{ outputFile: "interop-evidence-wasm.json" },
					],
				]
			: "list",
	use: { browserName, launchOptions },
	webServer: {
		command: "WT_IDLE_TIMEOUT_MS=60000 bun run wasm-server.ts",
		cwd: join(__dirname),
		url: "http://127.0.0.1:4436", // Health endpoint (QUIC on 4435 doesn't respond to HTTP GET)
		reuseExistingServer: false,
		timeout: 30000,
	},
	projects: [
		{
			name: `${browserName}-webtransport-wasm`,
			use: { browserName },
		},
	],
});
