import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getCertHashBase64 } from "./cert-hash.ts";
import {
	android,
	bundles,
	check,
	commit,
	type RecordRow,
	required,
} from "./native-matrix.ts";

const product = process.argv[2] ?? "";
if (![...required, "ios-simulator"].includes(product))
	throw new Error("unknown browser");
const mobile = Object.hasOwn(android, product) || product === "safari-ios";
const trusted = !!process.env.WT_BROWSER_CERT;
const host = process.env.WT_BROWSER_HOST ?? "127.0.0.1";
if (
	!/^[a-zA-Z0-9.-]+$/.test(host) ||
	(mobile &&
		(!trusted || !process.env.WT_BROWSER_BIND || !process.env.WT_DEVICE))
)
	throw new Error(
		"device runs require trusted TLS, host, bind address and device model",
	);
const binaries: Record<string, string> =
	process.platform === "darwin"
		? {
				chrome: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
				firefox: "/Applications/Firefox.app/Contents/MacOS/firefox",
				brave: "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
				edge: "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
				opera: "/Applications/Opera.app/Contents/MacOS/Opera",
			}
		: {
				chrome: "google-chrome",
				edge: "microsoft-edge",
				firefox: "firefox",
				opera: "opera",
				brave: "brave-browser",
			};
const binary = process.env.BROWSER_BINARY ?? binaries[product];
process.env.WEBTRANSPORT_INTEROP_QUIC_PORT = "0";
process.env.WEBTRANSPORT_INTEROP_HEALTH_PORT = "0";
const { wtServer, healthServer } = await import("./addon-server.ts");
const origin = "https://" + host + ":" + wtServer.address.port;
const pin = trusted ? "" : getCertHashBase64();
if (!trusted && !pin) throw new Error("missing pin");
const token = crypto.randomUUID();
const profile = mkdtempSync(join(tmpdir(), "wt-browser-"));
const { promise, resolve, reject } = Promise.withResolvers<unknown>();
const http = Bun.serve({
	hostname: mobile ? process.env.WT_BROWSER_BIND : "127.0.0.1",
	...(mobile
		? {
				tls: {
					cert: Bun.file(process.env.WT_BROWSER_CERT!),
					key: Bun.file(process.env.WT_BROWSER_KEY!),
				},
			}
		: {}),
	port: 0,
	maxRequestBodySize: 8192,
	async fetch(req) {
		const path = new URL(req.url).pathname;
		if (path === "/probe.js")
			return new Response(Bun.file(join(import.meta.dir, "native-probe.js")));
		if (path !== "/" + token) return new Response(null, { status: 404 });
		if (req.method === "POST") {
			if (req.headers.get("origin") !== new URL(req.url).origin)
				return new Response(null, { status: 403 });
			resolve(await req.json());
			return new Response("OK");
		}
		return new Response(
			`<!doctype html><body>Testing<script type="module">
 import {probe} from "/probe.js";
 const result={ua:navigator.userAgent, capability:typeof WebTransport==="function"};
 try{result.steps=await probe("${origin}","${pin}")}catch(e){result.error=String(e)}
 document.body.textContent=JSON.stringify(result);
 await fetch(location.href,{method:"POST",body:JSON.stringify(result)});
 </script>`,
			{ headers: { "Content-Type": "text/html" } },
		);
	},
});
const url = mobile
	? "https://" + host + ":" + http.port + "/" + token
	: http.url.href + token;
const timer = setTimeout(() => reject(new Error("browser timeout")), 65000);
let child: Bun.Subprocess | undefined;
try {
	let version = "";
	if (!mobile && product !== "ios-simulator") {
		if (process.platform === "darwin") {
			const bundle =
				product === "safari"
					? "/Applications/Safari.app"
					: binary?.split("/Contents/MacOS/")[0];
			const plist = (key: string) =>
				execFileSync(
					"/usr/libexec/PlistBuddy",
					["-c", "Print :" + key, bundle + "/Contents/Info.plist"],
					{ encoding: "utf8", timeout: 5000 },
				).trim();
			if (plist("CFBundleIdentifier") !== bundles[product])
				throw new Error("wrong browser bundle");
			version = plist("CFBundleShortVersionString");
		} else {
			const line = execFileSync(binary!, ["--version"], {
				encoding: "utf8",
				timeout: 10000,
			});
			const name: Record<string, string> = {
				chrome: "Google Chrome",
				firefox: "Mozilla Firefox",
				edge: "Microsoft Edge",
				opera: "Opera",
				brave: "Brave",
			};
			if (!name[product] || !line.includes(name[product]!))
				throw new Error("wrong browser executable");
			version = line.match(/\d+(?:\.\d+)+/)?.[0] ?? "";
		}
	}
	if (mobile)
		console.log(
			"Open in " + product + " on " + process.env.WT_DEVICE + " " + url,
		);
	else if (product === "safari") execFileSync("open", ["-a", "Safari", url]);
	else if (product === "ios-simulator")
		execFileSync("xcrun", [
			"simctl",
			"openurl",
			process.env.SIMULATOR_ID!,
			url,
		]);
	else {
		if (!binary) throw new Error("missing binary");
		const args =
			product === "firefox"
				? ["-headless", "-no-remote", "-profile", profile]
				: ["--headless=new", "--no-first-run", "--user-data-dir=" + profile];
		child = Bun.spawn([binary, ...args, url], {
			stdout: "ignore",
			stderr: "inherit",
		});
		child.exited.then(() => reject(new Error("early browser exit")));
	}
	const result = (await promise) as RecordRow["result"];
	if (result.error) throw new Error(result.error);
	const ios = product === "ios-simulator" || product === "safari-ios";
	if (ios || mobile) {
		const pattern = ios
			? /Version\/([0-9.]+)/
			: product === "samsung-internet"
				? /SamsungBrowser\/([0-9.]+)/
				: product === "firefox-android"
					? /Firefox\/([0-9.]+)/
					: /Chrome\/([0-9.]+)/;
		version = result.ua.match(pattern)?.[1] ?? "";
	}
	const row = {
		product,
		version,
		platform: ios ? "ios" : mobile ? "android" : process.platform,
		device: mobile ? process.env.WT_DEVICE! : ios ? "simulator" : process.arch,
		commit: commit(),
		certificate: trusted ? "trusted" : "pinned",
		result,
	};
	check(row, commit());
	console.log(JSON.stringify(row));
	await Bun.write(
		".release-evidence/browsers/" + product + ".json",
		JSON.stringify(row, null, 2) + "\n",
	);
} finally {
	clearTimeout(timer);
	child?.kill();
	if (child) await Promise.race([child.exited, Bun.sleep(2000)]);
	child?.kill(9);
	http.stop(true);
	healthServer.close();
	await wtServer.close();
	rmSync(profile, { recursive: true, force: true, maxRetries: 3 });
}
