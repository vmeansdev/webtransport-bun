type CloseInfo = { closeCode?: number; reason?: string };
type Peer = {
	close(info: CloseInfo): void;
	closed: Promise<CloseInfo>;
};

// Serialized by Playwright. Keep this function independent of module scope.
export async function closeReconnect(
	peer: Peer,
	reason: string,
	timeoutMs: number,
	withTimeout: <T>(p: PromiseLike<T>, ms: number, label: string) => Promise<T>,
): Promise<void> {
	peer.close({ closeCode: 0, reason });
	const outcome = await withTimeout(peer.closed, timeoutMs, "reconnect closed");
	if (outcome.closeCode !== 0 || outcome.reason !== reason)
		throw new Error("unexpected reconnect close outcome");
}

declare global {
	var __wtCloseReconnect: typeof closeReconnect;
}

export type Reclamation = {
	closeEvents: { code: number; reason: string }[];
	sessionsActive: number;
	sessionTasksActive: number;
	streamTasksActive: number;
};

export function reclaimed(snapshot: Reclamation, reasons: string[]): boolean {
	return (
		snapshot.sessionsActive === 0 &&
		snapshot.sessionTasksActive === 0 &&
		snapshot.streamTasksActive === 0 &&
		reasons.length === 8 &&
		new Set(reasons).size === 8 &&
		reasons.every((reason) => {
			const matching = snapshot.closeEvents.filter((e) => e.reason === reason);
			return matching.length === 1 && matching[0]?.code === 0;
		})
	);
}
