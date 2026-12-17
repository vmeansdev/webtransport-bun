import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	remoteTagCommit,
	runGh,
	sha256Hex,
	viewRelease,
} from "../../release-evidence-lib.ts";
import { log } from "./args.ts";

/** Base delay of the read-back and delete retries (doubling per attempt).
 * Tests shorten it through RELEASE_EVIDENCE_RETRY_MS. */
export function retryBaseMs(): number {
	const raw = Number(process.env.RELEASE_EVIDENCE_RETRY_MS ?? "1000");
	return Number.isFinite(raw) && raw >= 0 ? raw : 1000;
}

export const RECONCILE_ATTEMPTS = 4;

export function withRetries<T>(attempt: () => T): T {
	let lastError: unknown;
	for (let i = 0; i < RECONCILE_ATTEMPTS; i += 1) {
		try {
			return attempt();
		} catch (error) {
			lastError = error;
			if (i + 1 < RECONCILE_ATTEMPTS) Bun.sleepSync(retryBaseMs() * 2 ** i);
		}
	}
	throw lastError;
}

/**
 * After any upload attempt, success or not: read the release back (with
 * bounded retries) and accept only a verified state -- still a mutable,
 * non-draft-changed pre-release whose tag points at the bound candidate,
 * holding every asset this invocation uploaded with the validated digest.
 * Anything else, including a read-back that cannot be completed, withdraws
 * every asset name this invocation tried to attach (deletes retried), and
 * fails naming what was withdrawn and what is still attached.
 */
export function reconcileUpload(ctx: {
	repository: string;
	tag: string;
	tagCommit: string;
	root: string;
	wasDraft: boolean;
	pending: { name: string; sha256: string }[];
	uploadFailure: string | undefined;
}): void {
	const { repository, tag, tagCommit, root, pending } = ctx;
	const problems: string[] = ctx.uploadFailure ? [ctx.uploadFailure] : [];
	try {
		const attached = withRetries(() => viewRelease(repository, tag, root));
		if (!attached) problems.push(`release ${tag} no longer exists`);
		else {
			if (!attached.isPrerelease)
				problems.push(`release ${tag} is no longer a pre-release`);
			if (attached.isImmutable)
				problems.push(`release ${tag} became immutable`);
			if (Boolean(attached.isDraft) !== ctx.wasDraft)
				problems.push(`release ${tag} changed its draft state`);
			for (const file of pending) {
				const remote = attached.assets.find(
					(asset) => asset.name === file.name,
				);
				if (!remote) {
					problems.push(`${file.name} is not attached`);
					continue;
				}
				const digest = remote.digest
					? remote.digest.replace(/^sha256:/, "")
					: withRetries(() => {
							const hashed = remoteSha256(repository, tag, file.name, root);
							if (hashed === undefined)
								throw new Error(`could not download ${file.name}`);
							return hashed;
						});
				if (digest !== file.sha256)
					problems.push(`${file.name} does not carry the validated bytes`);
			}
		}
		const tagNow = withRetries(() => remoteTagCommit(repository, tag, root));
		if (tagNow !== tagCommit)
			problems.push(
				`tag ${tag} now points to ${tagNow}, not the evidence candidate ${tagCommit}`,
			);
	} catch (error) {
		problems.push(
			`the release could not be read back to verify it (${error instanceof Error ? error.message.split("\n")[0] : String(error)})`,
		);
	}
	if (problems.length === 0) {
		log(
			`attached ${pending.length} asset(s) to ${tag}; release state and every digest verified`,
		);
		return;
	}
	const withdrawn: string[] = [];
	const absent: string[] = [];
	const stranded: string[] = [];
	for (const file of pending) {
		let outcome: "deleted" | "absent" | "failed" = "failed";
		try {
			outcome = withRetries(() => {
				const deleted = runGh(
					[
						"release",
						"delete-asset",
						tag,
						file.name,
						"--repo",
						repository,
						"--yes",
					],
					root,
				);
				if (deleted.status === 0) return "deleted" as const;
				if (/not found|HTTP 404/i.test(deleted.stderr))
					return "absent" as const;
				throw new Error(
					deleted.stderr.trim().split("\n")[0] ?? "delete failed",
				);
			});
		} catch {
			outcome = "failed";
		}
		(outcome === "deleted"
			? withdrawn
			: outcome === "absent"
				? absent
				: stranded
		).push(file.name);
	}
	throw new Error(
		[
			stranded.length > 0
				? `upload to ${tag} could not be verified; withdrawal incomplete:`
				: absent.length > 0
					? `upload to ${tag} could not be verified; no attempted assets remain attached:`
					: `upload to ${tag} could not be verified; every asset it tried to attach was withdrawn:`,
			...problems.map((p) => ` - ${p}`),
			`withdrawn: ${withdrawn.join(", ") || "none"}`,
			`not attached: ${absent.join(", ") || "none"}`,
			...(stranded.length > 0
				? [
						`STILL ATTACHED (could not be deleted; remove them by hand now): ${stranded.join(", ")}`,
					]
				: []),
		].join("\n"),
	);
}

export function remoteSha256(
	repository: string,
	tag: string,
	name: string,
	root: string,
): string | undefined {
	const work = mkdtempSync(join(tmpdir(), "release-evidence-check-"));
	try {
		const result = runGh(
			[
				"release",
				"download",
				tag,
				"--repo",
				repository,
				"--dir",
				work,
				"--pattern",
				name,
			],
			root,
		);
		const path = join(work, name);
		if (result.status !== 0 || !existsSync(path)) return undefined;
		return sha256Hex(new Uint8Array(readFileSync(path)));
	} finally {
		rmSync(work, { recursive: true, force: true });
	}
}
