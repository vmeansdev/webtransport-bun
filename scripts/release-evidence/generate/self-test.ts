import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, symlink } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import {
	headCommit,
	outputRoot,
	requiredRecordFields,
	schemaPath,
} from "./context.ts";
import {
	ensureOutputDirs,
	getCommandsDir,
	readJson,
	resolveInsideOutput,
	writeJsonNew,
} from "./output-fs.ts";
import {
	type CommandRecord,
	fail,
	validateCommandRecord,
	validateSummaryRecord,
} from "./validation.ts";
import { writeRecordFromFile, writeSummary } from "./writers.ts";

export async function runSelfTest(): Promise<void> {
	await readJson(schemaPath);
	const selfTestRoot = path.join(outputRoot, "self-test");
	const externalTestRoot = await mkdtemp(
		path.join(os.tmpdir(), "webtransport-release-evidence-"),
	);
	await rm(selfTestRoot, { recursive: true, force: true });
	try {
		await ensureOutputDirs(selfTestRoot);

		const validRecord: CommandRecord = {
			schemaVersion: 1,
			kind: "command",
			name: "self-test",
			commit: headCommit,
			platform: {
				os: os.platform(),
				arch: os.arch(),
				runtime: "bun",
			},
			toolchain: {
				name: "bun",
				version: Bun.version,
			},
			command: ["bun", "scripts/generate-release-evidence.ts", "--self-test"],
			exitCode: 0,
			startedAt: "2026-07-21T00:00:00.000Z",
			finishedAt: "2026-07-21T00:00:01.000Z",
			artifactSha256: createHash("sha256")
				.update("self-test-artifact")
				.digest("hex"),
		};

		validateCommandRecord(validRecord);

		for (const field of requiredRecordFields) {
			const invalid = { ...validRecord } as Record<string, unknown>;
			delete invalid[field];
			try {
				validateCommandRecord(invalid);
				fail(`Expected missing ${field} to fail validation`);
			} catch (error) {
				const message = error instanceof Error ? error.message : String(error);
				if (!message.includes(field)) {
					fail(`Missing ${field} produced the wrong error: ${message}`);
				}
			}
		}

		try {
			validateCommandRecord({
				...validRecord,
				commit: "0000000000000000000000000000000000000000",
			});
			fail("Expected mismatched commit to fail validation");
		} catch (error) {
			const message = error instanceof Error ? error.message : String(error);
			if (!message.includes("does not match HEAD")) {
				fail(`Mismatched commit produced the wrong error: ${message}`);
			}
		}

		const tempInputPath = path.join(selfTestRoot, "self-test-input.json");
		await writeJsonNew(tempInputPath, validRecord);
		const recordPath = await writeRecordFromFile(
			"self-test",
			tempInputPath,
			selfTestRoot,
		);
		const selfTestCommandsDir = getCommandsDir(selfTestRoot);
		if (!recordPath.startsWith(`${selfTestCommandsDir}${path.sep}`)) {
			fail(`Record path escaped commands dir: ${recordPath}`);
		}

		const writtenRecord = validateCommandRecord(await readJson(recordPath));
		if (writtenRecord.commit !== headCommit) {
			fail("Written record commit drifted");
		}

		try {
			resolveInsideOutput("../escape.json", selfTestRoot);
			fail("Expected path escape to be rejected");
		} catch (error) {
			const message = error instanceof Error ? error.message : String(error);
			if (!message.includes("outside")) {
				fail(`Escape rejection produced the wrong error: ${message}`);
			}
		}

		const externalTarget = path.join(externalTestRoot, "outside.json");
		await Bun.write(externalTarget, "outside remains unchanged\n");
		const destinationSymlink = path.join(
			selfTestCommandsDir,
			"symlink-destination.json",
		);
		await symlink(externalTarget, destinationSymlink);
		try {
			await writeRecordFromFile(
				"symlink-destination",
				tempInputPath,
				selfTestRoot,
			);
			fail("Expected a symlinked destination to be rejected");
		} catch (error) {
			const message = error instanceof Error ? error.message : String(error);
			if (!message.includes("EEXIST") && !message.includes("symlink")) {
				fail(`Symlink destination produced the wrong error: ${message}`);
			}
		}
		if (
			(await readFile(externalTarget, "utf8")) !== "outside remains unchanged\n"
		) {
			fail("Symlinked destination modified a file outside the evidence root");
		}

		const parentSymlink = path.join(selfTestRoot, "symlink-parent");
		await symlink(externalTestRoot, parentSymlink);
		try {
			await writeJsonNew(path.join(parentSymlink, "escaped.json"), validRecord);
			fail("Expected a symlinked parent to be rejected");
		} catch (error) {
			const message = error instanceof Error ? error.message : String(error);
			if (!message.includes("symlink")) {
				fail(`Symlink parent produced the wrong error: ${message}`);
			}
		}

		const writtenSummaryPath = await writeSummary(selfTestRoot);
		const writtenSummary = validateSummaryRecord(
			await readJson(writtenSummaryPath),
		);
		if (writtenSummary.recordCount !== 1) {
			fail(
				`Expected one self-test record, received ${writtenSummary.recordCount}`,
			);
		}
	} finally {
		await rm(selfTestRoot, { recursive: true, force: true });
		await rm(externalTestRoot, { recursive: true, force: true });
	}

	console.log("self-test: PASS");
}
