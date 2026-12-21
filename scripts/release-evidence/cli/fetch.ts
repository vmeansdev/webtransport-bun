import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";
import { REPOSITORY, runGh } from "../../release-evidence-lib.ts";
import { type Args, many, one, required, rootOf, UsageError } from "./args.ts";
import { packageEvidence } from "./package-evidence.ts";
import {
	loadTarget,
	slug,
	targetCommit,
	targetRepository,
} from "./package-target.ts";
import { checkPublishInput } from "./publish-input.ts";
import { verifiedRunProducer } from "./run-producer.ts";

// --------------------------------------------------------------------------- fetch

export function fetchCommand(args: Args): void {
	const root = rootOf(args);
	const target = loadTarget(args, root, one(args, "--repo"));
	const commit = targetCommit(target);
	const repository = one(args, "--repo") ?? targetRepository(target);
	if (!REPOSITORY.test(repository))
		throw new UsageError("--repo must be owner/name");
	const runId = required(args, "--run");
	if (!/^\d+$/.test(runId))
		throw new UsageError("--run must be a numeric run id");
	const artifact = required(args, "--artifact");
	if (!/^[A-Za-z0-9._-]+$/.test(artifact))
		throw new UsageError("--artifact must be a plain artifact name");
	const producer = verifiedRunProducer(
		root,
		repository,
		runId,
		one(args, "--workflow"),
		commit,
		one(args, "--status") ?? "passed",
		artifact,
		many(args, "--claim"),
	);

	const work = mkdtempSync(join(tmpdir(), "release-evidence-fetch-"));
	try {
		const into = join(work, artifact);
		const download = runGh(
			[
				"run",
				"download",
				runId,
				"--repo",
				repository,
				"--name",
				artifact,
				"--dir",
				into,
			],
			root,
		);
		if (download.status !== 0)
			throw new Error(
				`could not download artifact ${artifact} from run ${runId}`,
			);
		if (
			many(args, "--claim").includes("package-artifact") &&
			(one(args, "--status") ?? "passed") === "passed"
		)
			checkPublishInput(into);
		const selects = many(args, "--select");
		const inputs =
			selects.length === 0
				? [into]
				: selects.map((select) => {
						const path = resolve(into, select);
						if (isAbsolute(select) || relative(into, path).startsWith(".."))
							throw new UsageError("--select must stay inside the artifact");
						return path;
					});
		packageEvidence(args, root, target, {
			inputs,
			producer,
			forbidden: many(args, "--forbid"),
			// One run can upload several artifacts (a soak segment and its
			// aggregate), so the artifact name is part of the default id.
			defaultId:
				`${many(args, "--claim")[0] ?? "evidence"}-${slug(artifact)}-${runId}-${producer.runAttempt}`.slice(
					0,
					120,
				),
		});
	} finally {
		rmSync(work, { recursive: true, force: true });
	}
}
