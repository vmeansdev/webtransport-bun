import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import {
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import ts from "typescript";
import { emitDeclarations } from "../../../../scripts/declarations-lib.ts";
import { generateCertForNames } from "../helpers/certs.js";
import { sleep, withTimeout } from "../helpers/harness.js";

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const PACKAGE_DIR = join(PROJECT_ROOT, "packages", "webtransport");
const PACKAGE_NAME = "@webtransport-bun/webtransport";
const guide = readFileSync(
	join(PROJECT_ROOT, "docs", "GETTING_STARTED.md"),
	"utf8",
);

function codeBlock(heading: string, lang: string): string {
	const section = guide.split(`\n## ${heading}\n`)[1]?.split(/\n## /)[0];
	const block = section?.split(`\`\`\`${lang}\n`)[1]?.split("\n```")[0];
	if (!block) throw new Error(`no ${lang} block under "## ${heading}"`);
	return block;
}

const serverSample = codeBlock("Minimal server example", "ts");
const clientSample = codeBlock("Client", "ts");

describe("Getting Started samples", () => {
	describe("type-check against the published declarations", () => {
		let dir = "";
		beforeAll(() => {
			dir = mkdtempSync(join(tmpdir(), "wt-gs-types-"));
			const pkg = join(dir, "node_modules", ...PACKAGE_NAME.split("/"));
			for (const [file, text] of emitDeclarations(
				join(PACKAGE_DIR, "tsconfig.build.json"),
			)) {
				mkdirSync(dirname(join(pkg, "dist", file)), { recursive: true });
				writeFileSync(join(pkg, "dist", file), text);
			}
			writeFileSync(
				join(pkg, "package.json"),
				JSON.stringify({
					name: PACKAGE_NAME,
					type: "module",
					exports: { ".": { types: "./dist/index.d.ts" } },
				}),
			);
			writeFileSync(
				join(dir, "package.json"),
				JSON.stringify({ type: "module" }),
			);
			writeFileSync(join(dir, "server.ts"), serverSample);
			writeFileSync(join(dir, "client.ts"), clientSample);
		}, 60_000);
		afterAll(() => rmSync(dir, { recursive: true, force: true }));

		const documentedLib = (
			JSON.parse(codeBlock("Requirements", "json")) as {
				compilerOptions: { lib: string[] };
			}
		).compilerOptions.lib;

		for (const lib of [["ESNext"], documentedLib]) {
			it(`compiles with lib ${JSON.stringify(lib)}`, () => {
				const program = ts.createProgram(
					[join(dir, "server.ts"), join(dir, "client.ts")],
					{
						lib: lib.map((name) => `lib.${name.toLowerCase()}.d.ts`),
						types: ["node"],
						typeRoots: [join(PROJECT_ROOT, "node_modules", "@types")],
						target: ts.ScriptTarget.ESNext,
						module: ts.ModuleKind.NodeNext,
						moduleResolution: ts.ModuleResolutionKind.NodeNext,
						strict: true,
						skipLibCheck: true,
						noEmit: true,
					},
				);
				const errors = ts
					.getPreEmitDiagnostics(program)
					.map((d) => ts.flattenDiagnosticMessageText(d.messageText, "\n"));
				expect(errors).toEqual([]);
			}, 60_000);
		}
	});

	it("the client finishes without an unhandled stream error", async () => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		if (!cert) throw new Error("openssl is required to make a test cert");
		const dir = mkdtempSync(join(tmpdir(), "wt-gs-run-"));
		const library = join(PACKAGE_DIR, "src", "index.ts");
		const localize = (sample: string) =>
			sample.replaceAll(`"${PACKAGE_NAME}"`, JSON.stringify(library));
		writeFileSync(join(dir, "cert.pem"), cert.certPem);
		writeFileSync(join(dir, "key.pem"), cert.keyPem);
		writeFileSync(
			join(dir, "server.ts"),
			localize(serverSample).replace("port: 4433", "port: 0"),
		);
		const serverLog = join(dir, "server.log");
		const server = Bun.spawn([process.execPath, "server.ts"], {
			cwd: dir,
			stdout: Bun.file(serverLog),
			stderr: "inherit",
		});
		try {
			const deadline = Date.now() + 10_000;
			const boundPort = () =>
				/Server listening on port (\d+)\r?\n/.exec(
					readFileSync(serverLog, "utf8"),
				)?.[1];
			let announced = boundPort();
			while (!announced) {
				if (Date.now() > deadline || server.exitCode !== null)
					throw new Error(`server did not start: exit ${server.exitCode}`);
				await sleep(50);
				announced = boundPort();
			}
			const port = Number(announced);
			expect(port).toBeGreaterThan(0);
			writeFileSync(
				join(dir, "client.ts"),
				localize(clientSample).replace("127.0.0.1:4433", `127.0.0.1:${port}`),
			);
			const runs: string[] = [];
			for (let i = 0; i < 10; i++) {
				const client = Bun.spawn([process.execPath, "client.ts"], {
					cwd: dir,
					stdout: "pipe",
					stderr: "pipe",
				});
				const code = await withTimeout(client.exited, 15_000, "client run", {
					onTimeout: () => client.kill(),
				});
				const out = await new Response(client.stdout).text();
				const err = await new Response(client.stderr).text();
				runs.push(`exit ${code}\n${out}${err}`);
			}
			for (const run of runs) {
				expect(run).toStartWith("exit 0\n");
				expect(run.split(/\r?\n/)).toContain("received: hello");
				expect(run).not.toContain("unhandled");
			}
		} finally {
			server.kill();
			await withTimeout(server.exited, 5000, "server exit").catch(() => {});
			cert.cleanup();
			rmSync(dir, { recursive: true, force: true });
		}
	}, 180_000);
});
