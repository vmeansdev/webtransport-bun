// The dictionary is required even if the browser omits every optional counter.
export function isDatagramStats(value: unknown): boolean {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}
