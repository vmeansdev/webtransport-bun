/** Retire a drained group and keep the cursor on the next active group. */
export function removeGroupFromRotation(
	order: number[],
	groupId: number,
	next: number,
): number {
	const idx = order.indexOf(groupId);
	if (idx >= 0) order.splice(idx, 1);
	if (next > idx && idx >= 0) next--;
	return Math.max(0, next);
}
