import { afterEach, describe, expect, it } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import { createDocTruthRunner, PROJECT_ROOT } from "../helpers/doc-truth-setup";

const { runPolicy, cleanup } = createDocTruthRunner();
afterEach(cleanup);

describe("operational alert examples", () => {
	it("are valid YAML and map every alert to a local runbook anchor", () => {
		const yamlPath = join(PROJECT_ROOT, "ops", "prometheus-alerts.yml");
		const runbookPath = join(PROJECT_ROOT, "ops", "README.md");
		const parsed = Bun.YAML.parse(readFileSync(yamlPath, "utf8")) as {
			groups?: Array<{
				rules?: Array<{
					alert?: string;
					annotations?: { runbook_url?: string };
				}>;
			}>;
		};
		const runbook = readFileSync(runbookPath, "utf8");
		const rules = parsed.groups?.flatMap((group) => group.rules ?? []) ?? [];
		// Reviewed against the incident-specific procedures in ops/README.md.
		const targets = new Map([
			["WebTransportQueuePressureHigh", "queue-pressure"],
			["WebTransportBackpressureTimeoutRateHigh", "backpressure-timeouts"],
			["WebTransportRateLimitingHigh", "rate-limiting"],
			["WebTransportHandshakeLatencyP99High", "handshake-health"],
			["WebTransportDatagramEnqueueLatencyP99High", "datagram-enqueue-latency"],
			["WebTransportStreamOpenLatencyP99High", "stream-open-latency"],
			["WebTransportLimitExceededRateHigh", "limit-exceeded"],
			["WebTransportTaskLeakSuspected", "task-leakage"],
			["WebTransportHandshakeFailureRatioHigh", "handshake-health"],
			["WebTransportCloseLatencyP99High", "close-latency"],
			["WebTransportSocketLeakSuspected", "socket-leakage"],
			["WebTransportRssGrowthSustained", "rss-trend"],
			["WebTransportEventLoopLagHigh", "event-loop-lag"],
		]);
		expect(rules.length, "complete alert inventory").toBe(targets.size);
		expect(new Set(rules.map((rule) => rule.alert)).size).toBe(rules.length);
		for (const rule of rules) {
			const anchor = targets.get(rule.alert ?? "");
			expect(anchor, "known alert name").toBeDefined();
			expect(rule.annotations?.runbook_url, "incident-specific runbook").toBe(
				`https://github.com/vmeansdev/webtransport-bun/blob/main/ops/README.md#${anchor}`,
			);
			expect(
				runbook.split(`<a id="${anchor}"></a>`).length - 1,
				"unique local runbook anchor",
			).toBe(1);
		}
	});

	it("ship one alert set in the rules file and the OPERATIONS.md table", () => {
		const parsed = Bun.YAML.parse(
			readFileSync(join(PROJECT_ROOT, "ops", "prometheus-alerts.yml"), "utf8"),
		) as {
			groups?: Array<{
				rules?: Array<{
					alert?: string;
					expr?: string;
					for?: string;
					labels?: { severity?: string; metric_owner?: string };
				}>;
			}>;
		};
		const squash = (v: string | undefined) =>
			(v ?? "").replace(/\s+/g, " ").trim();
		const yml = new Map(
			(parsed.groups ?? [])
				.flatMap((group) => group.rules ?? [])
				.map((rule) => [
					rule.alert ?? "",
					{
						expr: squash(rule.expr),
						for: rule.for ?? "",
						severity: rule.labels?.severity ?? "",
						owner: rule.labels?.metric_owner ?? "",
					},
				]),
		);

		const operations = readFileSync(
			join(PROJECT_ROOT, "docs", "OPERATIONS.md"),
			"utf8",
		);
		const section = operations
			.split("## Alert rules and paging thresholds")[1]
			?.split(/\n## /)[0];
		expect(section).toBeTruthy();
		const doc = new Map<
			string,
			{ expr: string; for: string; severity: string; owner: string }
		>();
		for (const line of (section ?? "").split("\n")) {
			const cells = line
				.split(/\s\|\s/)
				.map((c) => c.replace(/^\||\|$/g, "").trim());
			const name = /^`(WebTransport\w+)`$/.exec(cells[0] ?? "")?.[1];
			if (!name) continue;
			expect(doc.has(name), name).toBe(false);
			doc.set(name, {
				expr: squash((cells[1] ?? "").replace(/^`|`$/g, "")),
				for: cells[2] ?? "",
				severity: cells[3] ?? "",
				owner: cells[4] ?? "",
			});
		}

		expect([...doc.keys()].sort()).toEqual([...yml.keys()].sort());
		for (const [name, rule] of yml) {
			expect(doc.get(name), name).toEqual(rule);
		}

		const queue = yml.get("WebTransportQueuePressureHigh");
		const forty = Math.ceil(0.4 * 512 * 1024 * 1024);
		expect(forty).toBe(214748365);
		expect(queue?.expr).toBe(
			`max by (server_id) (webtransport_queued_bytes_global) > ${forty}`,
		);
	});

	it("use the server_id label that the metrics documentation shows", () => {
		const yaml = readFileSync(
			join(PROJECT_ROOT, "ops", "prometheus-alerts.yml"),
			"utf8",
		);
		const metrics = readFileSync(
			join(PROJECT_ROOT, "docs", "METRICS.md"),
			"utf8",
		);
		const used = new Set<string>();
		for (const m of yaml.matchAll(/\b(?:by|on) \(([^)]*)\)/g)) {
			for (const label of (m[1] ?? "").split(",")) used.add(label.trim());
		}
		used.delete("le");
		for (const label of used) {
			if (label === "service") continue; // application-owned series
			expect(metrics.includes(`{ ${label}: "main" }`), label).toBe(true);
		}
		expect(used.has("server_id"), "alert label inventory").toBe(true);
		const jsdoc = readFileSync(
			join(
				PROJECT_ROOT,
				"packages",
				"webtransport",
				"src",
				"native",
				"server",
				"prometheus.ts",
			),
			"utf8",
		);
		const operations = readFileSync(
			join(PROJECT_ROOT, "docs", "OPERATIONS.md"),
			"utf8",
		);
		for (const [source, text] of [
			["JSDoc", jsdoc.replace(/^\s*\* ?/gm, "")],
			["operations", operations],
		] as const) {
			const examples = [
				...text.matchAll(/```(?:ts|typescript)\s*\n([\s\S]*?)```/g),
			]
				.map((m) => m[1] ?? "")
				.filter((code) => /\bmetricsToPrometheus\s*\(/.test(code));
			expect(examples.length, source).toBeGreaterThan(0);
			for (const code of examples) {
				const file = ts.createSourceFile(
					"example.ts",
					code,
					ts.ScriptTarget.Latest,
				);
				let calls = 0;
				function visit(node: ts.Node) {
					if (
						ts.isCallExpression(node) &&
						node.expression.getText(file) === "metricsToPrometheus"
					) {
						const arg = node.arguments[1];
						calls++;
						const labels =
							arg && ts.isObjectLiteralExpression(arg)
								? arg.properties.map((prop) => {
										if (
											!ts.isPropertyAssignment(prop) ||
											!(
												ts.isIdentifier(prop.name) ||
												ts.isStringLiteral(prop.name)
											)
										)
											return "invalid";
										return prop.name.text;
									})
								: [];
						expect(
							labels.filter(
								(key) =>
									key === "server_id" ||
									key === "serverId" ||
									key === "invalid",
							),
							source + " exporter labels",
						).toEqual(["server_id"]);
					}
					ts.forEachChild(node, visit);
				}
				visit(file);
				expect(calls, source).toBeGreaterThan(0);
			}
		}
	});

	it("rejects broken relative cross-links in AGENTS.md and docs/", () => {
		const brokenAgents = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "AGENTS.md"),
				"# Map\n- Broken: [missing](docs/DOES_NOT_EXIST.md)\n",
			);
		});
		expect(brokenAgents.status).toBe(1);
		expect(brokenAgents.stderr).toContain("broken relative link");
		expect(brokenAgents.stderr).toContain("docs/DOES_NOT_EXIST.md");

		const brokenDocs = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "GUIDE.md"),
				"# Guide\nSee [spec](NO_SUCH_FILE.md#section).\n",
			);
		});
		expect(brokenDocs.status).toBe(1);
		expect(brokenDocs.stderr).toContain("docs/GUIDE.md");
		expect(brokenDocs.stderr).toContain("NO_SUCH_FILE.md#section");

		const escaping = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "GUIDE.md"),
				"# Guide\nSee [outside](../../outside.md).\n",
			);
		});
		expect(escaping.status).toBe(1);
		expect(escaping.stderr).toContain("escapes the repository root");
	});

	it("ignores external URLs, anchors, and code blocks when checking cross-links", () => {
		const ok = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "AGENTS.md"),
				[
					"# Map",
					"- Valid: [arch](docs/ARCHITECTURE.md#threading)",
					"- External: [site](https://example.com/missing.md)",
					"- Anchor: [local](#map)",
					"- Inline code: `[fake](docs/NOPE.md)`",
					"```md",
					"[fenced](docs/ALSO_NOPE.md)",
					"```",
				].join("\n"),
			);
		});
		expect(ok.status, ok.stderr).toBe(0);
	});

	for (const ending of ["", "\n", "\r\n"]) {
		it(`accepts 100 AGENTS.md lines with ending ${JSON.stringify(ending)}`, () => {
			const exact = runPolicy((_fixture, root) => {
				const lines = Array.from({ length: 100 }, (_, i) => `- line ${i + 1}`);
				writeFileSync(
					join(root, "AGENTS.md"),
					lines.join(ending || "\n") + ending,
				);
			});
			expect(exact.status, exact.stderr).toBe(0);
		});
	}

	for (const ending of ["", "\n", "\r\n"]) {
		it(`rejects 101 AGENTS.md lines with ending ${JSON.stringify(ending)}`, () => {
			const bloated = runPolicy((_fixture, root) => {
				const lines = Array.from({ length: 101 }, (_, i) => `- line ${i + 1}`);
				writeFileSync(
					join(root, "AGENTS.md"),
					lines.join(ending || "\n") + ending,
				);
			});
			expect(bloated.status).toBe(1);
			expect(bloated.stderr).toContain("AGENTS.md");
			expect(bloated.stderr).toContain("101 lines (max 100)");
		});
	}
	it("counts a final blank line in AGENTS.md", () => {
		const blank = runPolicy((_fixture, root) =>
			writeFileSync(join(root, "AGENTS.md"), "item\n".repeat(100) + "\n"),
		);
		expect(blank.status).toBe(1);
		expect(blank.stderr).toContain("101 lines (max 100)");
	});

	it("rejects a contradictory no-environment-override claim in ARCHITECTURE.md", () => {
		const contradictory = runPolicy((_fixture, root) => {
			const archPath = join(root, "docs", "ARCHITECTURE.md");
			const existing = readFileSync(archPath, "utf8");
			writeFileSync(
				archPath,
				`${existing}\nIt is a hardcoded constant with no environment override.\n`,
			);
		});
		expect(contradictory.status).toBe(1);
		expect(contradictory.stderr).toContain("with no environment override");
	});
});
