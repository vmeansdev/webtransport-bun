import {
	arr,
	bool,
	ident,
	int,
	iso,
	lit,
	log,
	nul,
	nullable,
	num,
	obj,
	oneOf,
	path,
	type Schema,
	str,
	text,
} from "./schema-builders.ts";

/** Documented interop server knobs (see tools/interop/verify-evidence.ts). */
const INTEROP_ENV_KEYS = [
	"WT_IDLE_TIMEOUT_MS",
	"WT_QPACK_MAX_TABLE_CAPACITY",
	"WEBTRANSPORT_INTEROP_HOST",
	"WEBTRANSPORT_INTEROP_QUIC_PORT",
	"WEBTRANSPORT_INTEROP_HEALTH_PORT",
	"WEBTRANSPORT_DATAGRAM_BATCH",
] as const;

const playwrightLocation = obj({ file: path(), line: int, column: int });
const playwrightAnnotation = obj(
	{ type: ident(64), description: text(400), location: playwrightLocation },
	["description", "location"],
);
const playwrightError = obj(
	{
		message: log(64 * 1024),
		stack: log(64 * 1024),
		location: playwrightLocation,
		snippet: log(16 * 1024),
		value: text(400),
	},
	["message", "stack", "location", "snippet", "value"],
);
const playwrightResult = obj(
	{
		workerIndex: int,
		parallelIndex: int,
		status: lit("passed", "failed", "timedOut", "skipped", "interrupted"),
		duration: num,
		error: playwrightError,
		errors: arr(playwrightError, 100),
		stdout: arr(obj({ text: log(256 * 1024) }), 10_000),
		stderr: arr(obj({ text: log(256 * 1024) }), 10_000),
		retry: int,
		startTime: iso,
		annotations: arr(playwrightAnnotation, 100),
		// Attachments (traces, screenshots, bodies) are not publishable.
		attachments: arr(nul, 0),
		errorLocation: playwrightLocation,
	},
	["error", "errorLocation"],
);
const playwrightTest = obj({
	timeout: int,
	annotations: arr(playwrightAnnotation, 100),
	expectedStatus: lit("passed", "failed", "timedOut", "skipped", "interrupted"),
	projectId: ident(64),
	projectName: ident(64),
	results: arr(playwrightResult, 100),
	status: lit("expected", "unexpected", "flaky", "skipped"),
});
const playwrightSpec = obj({
	title: text(300),
	ok: bool,
	tags: arr(ident(64), 50),
	tests: arr(playwrightTest, 100),
	id: str({
		kind: "pattern",
		pattern: /^[0-9a-f]{20}-[0-9a-f]{20}$/,
		label: "Playwright test id",
	}),
	file: path(),
	line: int,
	column: int,
});
// Suites nest; a fixed depth keeps the schema finite.
let playwrightSuite: Schema = obj(
	{
		title: text(300),
		file: path(),
		line: int,
		column: int,
		specs: arr(playwrightSpec, 1000),
	},
	["line", "column"],
);
for (let depth = 0; depth < 6; depth += 1)
	playwrightSuite = obj(
		{
			title: text(300),
			file: path(),
			line: int,
			column: int,
			specs: arr(playwrightSpec, 1000),
			suites: arr(playwrightSuite, 200),
		},
		["line", "column", "suites"],
	);
export const playwrightReport = obj({
	config: obj(
		{
			configFile: path(),
			rootDir: path(),
			forbidOnly: bool,
			fullyParallel: bool,
			globalSetup: nullable(path()),
			globalTeardown: nullable(path()),
			globalTimeout: int,
			grep: oneOf(obj({}), arr(obj({}), 10)),
			grepInvert: nullable(oneOf(obj({}), arr(obj({}), 10))),
			maxFailures: int,
			metadata: obj({ actualWorkers: int }, ["actualWorkers"]),
			preserveOutput: ident(32),
			projects: arr(
				obj(
					{
						outputDir: path(),
						repeatEach: int,
						retries: int,
						metadata: obj({ actualWorkers: int }, ["actualWorkers"]),
						id: ident(64),
						name: ident(64),
						testDir: path(),
						testIgnore: arr(path(200), 20),
						testMatch: arr(text(200), 20),
						timeout: int,
					},
					[],
				),
				20,
			),
			quiet: bool,
			reporter: arr(
				arr(oneOf(path(), nul, obj({ outputFile: path() }, ["outputFile"])), 2),
				10,
			),
			reportSlowTests: nullable(obj({ max: int, threshold: int })),
			runAgents: ident(32),
			shard: nullable(obj({ current: int, total: int })),
			tags: arr(ident(64), 50),
			updateSnapshots: ident(32),
			updateSourceMethod: ident(32),
			version: ident(32),
			workers: int,
			webServer: nullable(
				obj(
					{
						command: text(400),
						cwd: path(),
						url: str({
							kind: "pattern",
							pattern: /^https?:\/\/(?:127\.0\.0\.1|localhost)(?::\d+)?\/?$/,
							label: "loopback URL",
						}),
						port: int,
						env: {
							t: "map",
							keys: INTEROP_ENV_KEYS,
							value: ident(64),
							maxKeys: INTEROP_ENV_KEYS.length,
						},
						reuseExistingServer: bool,
						timeout: int,
						stdout: ident(16),
						stderr: ident(16),
						name: ident(64),
						// Playwright's readiness wait: a RegExp, which JSON-serializes
						// to an empty object, so nothing but `{}` is accepted.
						wait: obj({ stdout: obj({}, []), stderr: obj({}, []) }, [
							"stdout",
							"stderr",
						]),
					},
					[
						"wait",
						"command",
						"cwd",
						"url",
						"port",
						"env",
						"reuseExistingServer",
						"timeout",
						"stdout",
						"stderr",
						"name",
					],
				),
			),
		},
		[
			"globalSetup",
			"globalTeardown",
			"grepInvert",
			"metadata",
			"runAgents",
			"tags",
			"updateSourceMethod",
			"webServer",
			"shard",
			"reportSlowTests",
		],
	),
	suites: arr(playwrightSuite, 1000),
	errors: arr(playwrightError, 100),
	stats: obj({
		startTime: iso,
		duration: num,
		expected: int,
		skipped: int,
		unexpected: int,
		flaky: int,
	}),
});
