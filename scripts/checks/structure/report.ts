export type Violation = { location: string; message: string };
export const violations: Violation[] = [];

export function report(location: string, message: string): void {
	violations.push({ location, message });
}
