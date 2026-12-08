import {
	arr,
	bool,
	ident,
	int,
	iso,
	lit,
	log,
	nullable,
	num,
	obj,
	oneOf,
	path,
	str,
	text,
} from "./schema-builders.ts";

const fuzzCommandResult = obj(
	{
		command: arr(text(400), 64),
		exitCode: int,
		stdout: log(),
		stderr: log(),
		stdoutBytes: int,
		stderrBytes: int,
		durationMs: num,
		timeoutMs: int,
		timedOut: bool,
		timeoutSignal: nullable(ident(16)),
		drainTimeoutMs: int,
		drainDurationMs: num,
		drainTimedOut: bool,
	},
	[
		"stdout",
		"stderr",
		"stdoutBytes",
		"stderrBytes",
		"durationMs",
		"timeoutMs",
		"timeoutSignal",
		"drainTimeoutMs",
		"drainDurationMs",
		"drainTimedOut",
	],
);
export const fuzzReleaseSmoke = obj(
	{
		createdAt: iso,
		fixedDurationSecs: num,
		toolchain: obj({
			rust: ident(32),
			cargo: text(200),
			cargoFuzz: text(200),
			llvmSymbolizer: path(),
		}),
		corpora: arr(
			obj({
				target: ident(64),
				files: arr(obj({ path: path(), bytes: int }), 100_000),
			}),
			100,
		),
		commandResults: arr(fuzzCommandResult, 100),
		crashRoot: path(),
		failures: arr(text(2000), 100),
	},
	["toolchain", "corpora", "commandResults", "crashRoot"],
);

const numberTuple = arr(oneOf(num, bool), 16);
const coverageSummaryPart = obj(
	{ count: int, covered: int, notcovered: int, percent: num },
	["notcovered", "covered", "percent"],
);
const coverageSummary = obj(
	{
		lines: coverageSummaryPart,
		functions: coverageSummaryPart,
		instantiations: coverageSummaryPart,
		regions: coverageSummaryPart,
		branches: coverageSummaryPart,
		mcdc: coverageSummaryPart,
	},
	["instantiations", "branches", "mcdc", "regions"],
);
export const llvmCovExport = obj(
	{
		data: arr(
			obj(
				{
					files: arr(
						obj(
							{
								filename: path(1024),
								segments: arr(numberTuple, 10_000_000),
								branches: arr(numberTuple, 10_000_000),
								mcdc_records: arr(
									arr(oneOf(num, bool, arr(oneOf(num, bool), 64)), 64),
									1_000_000,
								),
								expansions: arr(
									obj(
										{
											filenames: arr(path(1024), 100),
											source_region: numberTuple,
											target_regions: arr(numberTuple, 1_000_000),
											branches: arr(numberTuple, 1_000_000),
											mcdc_records: arr(
												arr(oneOf(num, bool, arr(oneOf(num, bool), 64)), 64),
												1_000_000,
											),
										},
										["branches", "mcdc_records"],
									),
									1_000_000,
								),
								summary: coverageSummary,
							},
							["segments", "branches", "mcdc_records", "expansions"],
						),
						100_000,
					),
					functions: arr(
						obj(
							{
								name: str({ kind: "symbol", max: 4096 }),
								count: int,
								regions: arr(numberTuple, 1_000_000),
								branches: arr(numberTuple, 1_000_000),
								mcdc_records: arr(
									arr(oneOf(num, bool, arr(oneOf(num, bool), 64)), 64),
									1_000_000,
								),
								filenames: arr(path(1024), 100),
							},
							["branches", "mcdc_records"],
						),
						10_000_000,
					),
					totals: coverageSummary,
				},
				["functions"],
			),
			16,
		),
		type: lit("llvm.coverage.json.export"),
		version: ident(16),
		// cargo-llvm-cov's own stamp on the export.
		cargo_llvm_cov: obj({ version: ident(32), manifest_path: path(1024) }),
	},
	["cargo_llvm_cov"],
);
