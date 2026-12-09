import type { ProofContext, ProofMember } from "./types.ts";

export function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

// ---------------------------------------------------------------------------
// helpers

export function parsedJson(
	members: ProofMember[],
): { name: string; doc: unknown }[] {
	const out: { name: string; doc: unknown }[] = [];
	for (const member of members) {
		if (!member.name.endsWith(".json")) continue;
		try {
			out.push({
				name: member.name,
				doc: JSON.parse(new TextDecoder().decode(member.data)),
			});
		} catch {
			// unparseable JSON is reported by the privacy scan
		}
	}
	return out;
}

export function positiveInt(value: unknown): value is number {
	return Number.isSafeInteger(value) && (value as number) > 0;
}

export function requireProvenance(ctx: ProofContext, what: string): string[] {
	return ctx.producerKind === "github-actions"
		? []
		: [
				`${what} is tool output; it must be fetched from the GitHub Actions run that produced it (release-evidence.ts fetch), whose head SHA binds it to the candidate`,
			];
}
