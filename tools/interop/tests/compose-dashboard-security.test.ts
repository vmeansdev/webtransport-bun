import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const root = resolve(import.meta.dir, "../../..");
const compose = readFileSync(
	resolve(root, "examples/compose-collab/docker-compose.yml"),
	"utf8",
);

describe("compose dashboard exposure", () => {
	// Keep module mocks in a child. Only the unrelated WebTransport service
	// and its certificate files are substituted. The HTTP listener is real.
	for (const host of [undefined, "localhost"]) {
		it(`serves the dashboard on ${host ?? "the default loopback"}`, () => {
			const env: NodeJS.ProcessEnv = { ...process.env, HTTP_PORT: "0" };
			if (host === undefined) delete env.HTTP_HOST;
			else env.HTTP_HOST = host;
			const result = Bun.spawnSync(
				[
					process.execPath,
					"-e",
					`
import { mock } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
const read = readFileSync;
const cert = read("crates/native/tests/fixtures/tls/ec-cert.pem", "utf8");
mock.module("node:fs", () => ({
 readFileSync(path, ...args) {
  if (String(path).endsWith("cert.pem")) return cert;
  if (String(path).endsWith("key.pem")) return "unused";
  return read(path, ...args);
 },
}));
mock.module(resolve("packages/webtransport/src/index.ts"), () => ({createServer:()=>({})}));
const serve=Bun.serve;
let listener;
Bun.serve=(options)=>listener=serve(options);
await import("./examples/compose-collab/server.ts");
const response=await fetch(new URL("/healthz",listener.url),{signal:AbortSignal.timeout(2000)});
console.log(JSON.stringify([listener.hostname,response.status,(await response.json()).ok]));
listener.stop(true);
process.exit(0);
`,
				],
				{ cwd: root, env, timeout: 6000 },
			);
			expect(result.exitCode, result.stderr.toString()).toBe(0);
			expect(
				JSON.parse(
					result.stdout.toString().trim().split("\n").at(-1) ?? "null",
				),
			).toEqual([host ?? "127.0.0.1", 200, true]);
		}, 8000);
	}
	it("publishes Docker HTTP on loopback", () => {
		const config = Bun.YAML.parse(compose) as {
			services: Record<string, { ports?: unknown[] }>;
		};
		const ports = config.services["wt-server"]?.ports;
		expect(ports).toEqual(["127.0.0.1:8080:8080/tcp", "4433:4433/udp"]);
	});
});
