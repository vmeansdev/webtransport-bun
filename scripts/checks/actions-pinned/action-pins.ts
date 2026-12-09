export const SHA40 = /^[0-9a-f]{40}$/i;
export const SHA256 = /^sha256:[0-9a-f]{64}$/i;

export function actionPinViolation(request: string): string | undefined {
	if (request.startsWith("./")) return undefined;
	if (request.startsWith("docker://")) {
		const digest = request.split("@").at(-1) ?? "";
		return SHA256.test(digest)
			? undefined
			: "container actions must use an immutable sha256 digest";
	}
	const separator = request.lastIndexOf("@");
	if (separator <= 0 || !SHA40.test(request.slice(separator + 1))) {
		return "third-party actions must be pinned to a 40-character commit SHA";
	}
	return undefined;
}
