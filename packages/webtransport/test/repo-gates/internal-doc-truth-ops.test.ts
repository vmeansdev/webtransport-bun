import { afterEach, describe, expect, it } from "bun:test";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import {
	createDocTruthRunner,
	PROJECT_ROOT,
	runBoundedCommand,
} from "../helpers/doc-truth-setup";

const { runPolicy, preparePolicy, runPreparedPolicy, cleanup } =
	createDocTruthRunner();
afterEach(cleanup);

function expectPolicyFailure(
	result: { status: number | null; stderr: string | null },
	diagnostic: string,
	label: string,
) {
	expect(result.status).toBe(1);
	expect(result.stderr, label).toContain(diagnostic);
}

// Check rendered Markdown so inert comments and fenced examples cannot
// stand in for live anchors, inline documentation or table rows.
function visible(markdown: string) {
	return Bun.markdown.html(markdown).replace(/<!--[\s\S]*?(?:-->|$)/g, "");
}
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
		const runbook = visible(readFileSync(runbookPath, "utf8"));
		const anchors: string[] = [];
		new HTMLRewriter()
			.on("[id]", {
				element(el) {
					anchors.push(el.getAttribute("id") ?? "");
				},
			})
			.transform(runbook);
		const rules = parsed.groups?.flatMap((group) => group.rules ?? []) ?? [];
		// Reviewed against the incident-specific procedures in ops/README.md.
		const procedures = new Map([
			["queue-pressure", "Queue pressure"],
			["backpressure-timeouts", "Backpressure timeouts"],
			["rate-limiting", "Rate limiting"],
			["handshake-health", "Handshake failures and latency"],
			["close-latency", "Close latency"],
			["datagram-enqueue-latency", "Datagram enqueue latency"],
			["stream-open-latency", "Stream open latency"],
			["limit-exceeded", "Limit exceeded"],
			["task-leakage", "Task leakage"],
			["socket-leakage", "Socket leakage"],
			["rss-trend", "RSS trend"],
			["event-loop-lag", "Event-loop lag"],
		]);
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
				anchors.filter((id) => id === anchor).length,
				"unique local runbook anchor",
			).toBe(1);
			const heading = procedures.get(anchor ?? "");
			expect(runbook, "anchor directly precedes matching incident").toMatch(
				new RegExp(`<a id="${anchor}"></a>(?:</p>)?\\s*<h2>${heading}</h2>`),
			);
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
		const section = visible(operations)
			.split("<h2>Alert rules and paging thresholds</h2>")[1]
			?.split("<h2>")[0];
		expect(section ?? "", "visible alert table").toContain("<table>");
		expect(section, "rendered alert columns in order").toContain(
			"<tr><th>Alert</th><th>Expression</th><th>For</th><th>Severity</th><th>Metric owner</th></tr>",
		);
		const doc = new Map<
			string,
			{ expr: string; for: string; severity: string; owner: string }
		>();
		for (const row of (section ?? "").matchAll(/<tr>(<td>[\s\S]*?)<\/tr>/g)) {
			const cells = [...(row[1] ?? "").matchAll(/<td>([\s\S]*?)<\/td>/g)].map(
				(match) =>
					(match[1] ?? "")
						.replace(/<\/?code>/g, "")
						.replaceAll("&gt;", ">")
						.replaceAll("&lt;", "<")
						.replaceAll("&quot;", '"')
						.replaceAll("&amp;", "&"),
			);
			expect(cells, "all alert columns").toHaveLength(5);
			const name = cells[0] ?? "";
			expect(doc.has(name), name).toBe(false);
			doc.set(name, {
				expr: squash(cells[1]),
				for: cells[2] ?? "",
				severity: cells[3] ?? "",
				owner: cells[4] ?? "",
			});
		}

		expect([...doc.keys()].sort(), "all active alert rows").toEqual(
			[...yml.keys()].sort(),
		);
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
		const rules = (
			Bun.YAML.parse(yaml) as {
				groups: {
					rules: {
						alert: string;
						expr: string;
						labels: { metric_owner: string };
					}[];
				}[];
			}
		).groups.flatMap((group) => group.rules);
		const owned = rules.filter(
			(rule) => rule.labels.metric_owner === "webtransport",
		);
		expect(owned, "alert label inventory").toHaveLength(8);
		expect(
			owned.map((rule) => rule.alert).sort(),
			"exporter owns the eight package metrics",
		).toEqual([
			"WebTransportBackpressureTimeoutRateHigh",
			"WebTransportDatagramEnqueueLatencyP99High",
			"WebTransportHandshakeLatencyP99High",
			"WebTransportLimitExceededRateHigh",
			"WebTransportQueuePressureHigh",
			"WebTransportRateLimitingHigh",
			"WebTransportStreamOpenLatencyP99High",
			"WebTransportTaskLeakSuspected",
		]);
		for (const rule of rules) {
			const expr = rule.expr.replace(/"(?:\\.|[^"\\])*"|#[^\n]*/g, "");
			const groups = [...expr.matchAll(/\b(by|on)\s*\(([^)]*)\)/g)].map(
				(match) => [
					match[1],
					...(match[2] ?? "").split(",").map((label) => label.trim()),
				],
			);
			const expected = (() => {
				switch (rule.alert) {
					case "WebTransportTaskLeakSuspected":
						return [
							["by", "server_id"],
							["on", "server_id"],
							["by", "server_id"],
						];
					case "WebTransportHandshakeFailureRatioHigh":
						return [
							["by", "service"],
							["by", "service"],
						];
					case "WebTransportCloseLatencyP99High":
						return [["by", "le", "service"]];
					case "WebTransportSocketLeakSuspected":
					case "WebTransportEventLoopLagHigh":
						return [["by", "service"]];
					case "WebTransportRssGrowthSustained":
						return [];
					default:
						return rule.alert.includes("LatencyP99")
							? [["by", "le", "server_id"]]
							: [["by", "server_id"]];
				}
			})();
			expect(groups, "active group labels for " + rule.alert).toEqual(expected);
		}
		expect(visible(metrics), "visible server_id label example").toContain(
			"<code>{ server_id: &quot;main&quot; }</code>",
		);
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
		const module = ts.createSourceFile(
			"prometheus.ts",
			jsdoc,
			ts.ScriptTarget.Latest,
			true,
		);
		const exporter = module.statements.find(
			(node) =>
				ts.isFunctionDeclaration(node) &&
				node.name?.text === "metricsToPrometheus",
		);
		if (!exporter) throw Error("missing Prometheus exporter");
		const documentation = ts
			.getJSDocCommentsAndTags(exporter)
			.filter(ts.isJSDoc)
			.map((node) => node.getText(module).replace(/^\s*\* ?/gm, ""))
			.join("\n");
		for (const [source, text] of [
			["JSDoc", documentation],
			["operations", operations],
		] as const) {
			const examples: string[] = [];
			Bun.markdown.render(text, {
				code(code, metadata) {
					const language = metadata?.language;
					if (
						(language === "ts" || language === "typescript") &&
						/\bmetricsToPrometheus\s*\(/.test(code)
					)
						examples.push(code);
					return code;
				},
			});
			expect(
				examples.length,
				source + " visible exporter examples",
			).toBeGreaterThan(0);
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
										if (
											prop.name.text === "server_id" &&
											(!ts.isStringLiteral(prop.initializer) ||
												prop.initializer.text !== "main")
										)
											return "invalid";
										// The exporter maps punctuation to underscores. A second
										// spelling such as server-id creates a duplicate series label.
										if (
											prop.name.text !== "server_id" &&
											prop.name.text.replace(/[^a-zA-Z0-9_]/g, "_") ===
												"server_id"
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
		// A correct example can coexist with contradictory guidance. The
		// exporter preserves camelCase, so those series lose the alert key.
		expect(metrics, "metrics guide must not recommend serverId").not.toContain(
			"serverId",
		);
		// OPERATIONS also documents the unrelated quicLb.serverId option.
		// Check inline and non-TypeScript exporter examples without banning it.
		expect(
			operations,
			"operations exporter examples must not use serverId",
		).not.toMatch(/\bmetricsToPrometheus\s*\([^)]*\bserverId\b/);
	});

	it("rejects broken relative cross-links in AGENTS.md and docs/", () => {
		const deadline = performance.now() + 5000;
		let primary: unknown;
		let failed = false;
		try {
			const root = preparePolicy();
			const run = (file: string, text: string) => {
				const path = join(root, file);
				const original = existsSync(path) ? readFileSync(path) : undefined;
				let primary: unknown;
				let failed = false;
				try {
					writeFileSync(path, text);
					return runPreparedPolicy(root, deadline);
				} catch (error) {
					failed = true;
					primary = error;
					throw error;
				} finally {
					try {
						if (original === undefined) rmSync(path, { force: true });
						else writeFileSync(path, original);
						if (
							original === undefined
								? existsSync(path)
								: !readFileSync(path).equals(original)
						)
							throw new Error(`fixture restoration mismatch: ${file}`);
					} catch (error) {
						if (failed)
							throw new AggregateError(
								[primary, error],
								"doc-truth restoration failed",
							);
						throw error;
					}
				}
			};
			const brokenAgents = run(
				"AGENTS.md",
				"# Map\n- Broken: [missing](docs/DOES_NOT_EXIST.md)\n",
			);
			expectPolicyFailure(
				brokenAgents,
				'AGENTS.md: broken relative link "docs/DOES_NOT_EXIST.md"',
				"missing link source map",
			);
			expect(brokenAgents.stderr).toContain("broken relative link");
			expect(brokenAgents.stderr).toContain("docs/DOES_NOT_EXIST.md");

			const brokenDocs = run(
				"docs/GUIDE.md",
				"# Guide\nSee [spec](NO_SUCH_FILE.md#section).\n",
			);
			expect(brokenDocs.status).toBe(1);
			expect(brokenDocs.stderr).toContain("docs/GUIDE.md");
			expect(brokenDocs.stderr).toContain("NO_SUCH_FILE.md#section");

			const escaping = run(
				"docs/GUIDE.md",
				"# Guide\nSee [outside](../../outside.md).\n",
			);
			expectPolicyFailure(
				escaping,
				'docs/GUIDE.md: relative link "../../outside.md" escapes the repository root',
				"escape source and destination",
			);
			expect(escaping.stderr).toContain("escapes the repository root");
		} catch (error) {
			failed = true;
			primary = error;
			throw error;
		} finally {
			try {
				cleanup();
				if (performance.now() >= deadline)
					throw new Error(
						"doc-truth shared deadline exceeded including cleanup",
					);
			} catch (error) {
				if (failed)
					throw new AggregateError(
						[primary, error],
						"doc-truth cleanup failed",
					);
				throw error;
			}
		}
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

describe("doc-truth process budget", () => {
	it("rejects infrastructure failures and unrelated diagnostics within the shared budget", () => {
		const options = { cwd: ".", env: {} };
		let now = 100;
		const timeouts: number[] = [];
		const signals: string[] = [];
		const fake = (result: object, elapsed = 0) => ({
			now: () => now,
			spawn: ((
				_command: string,
				_args: string[],
				opts: { timeout: number; killSignal: string },
			) => {
				timeouts.push(opts.timeout);
				signals.push(opts.killSignal);
				now += elapsed;
				return result;
			}) as unknown as typeof import("node:child_process").spawnSync,
		});
		const ok = {
			status: 0,
			signal: null,
			error: undefined,
			stderr: "",
			stdout: "",
		};
		const valid = runBoundedCommand("cli", [], options, 5100, fake(ok));
		expect(valid.status).toBe(0);
		const rejected = { ...ok, status: 1, stderr: "intended rejection" };
		expectPolicyFailure(
			runBoundedCommand("cli", [], options, 5100, fake(rejected)),
			"intended rejection",
			"fixture",
		);
		expect(() =>
			expectPolicyFailure(
				runBoundedCommand("cli", [], options, 5100, fake(rejected)),
				"different",
				"fixture",
			),
		).toThrow();
		for (const result of [
			{ ...ok, status: null, error: new Error("spawn failed") },
			{ ...ok, status: null, error: new Error("ETIMEDOUT") },
			{ ...ok, status: null, signal: "SIGTERM" },
			{ ...ok, status: null },
		])
			expect(() =>
				runBoundedCommand("cli", [], options, 5100, fake(result)),
			).toThrow("infrastructure");
		timeouts.length = 0;
		signals.length = 0;
		for (let i = 0; i < 3; i++)
			runBoundedCommand("cli", [], options, 5100, fake(ok, 1600));
		expect(timeouts).toEqual([4750, 3150, 1550]);
		expect(signals).toEqual(["SIGKILL", "SIGKILL", "SIGKILL"]);
		const before = timeouts.length;
		expect(() => runBoundedCommand("cli", [], options, 5100, fake(ok))).toThrow(
			"budget exhausted",
		);
		expect(timeouts.length).toBe(before);
		now = 100;
		expect(() =>
			runBoundedCommand("cli", [], options, 5100, fake(ok, 5000)),
		).toThrow("deadline");
	});
});
