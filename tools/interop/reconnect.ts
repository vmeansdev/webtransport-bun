export function observedClose(info: { code?: number; reason?: string }) {
	const { code, reason } = info;
	if (
		typeof code !== "number" ||
		!Number.isInteger(code) ||
		code < 0 ||
		code > 0xffffffff ||
		typeof reason !== "string"
	)
		throw Error("invalid server close evidence");
	return { code, reason };
}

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

export function cycleReclaimed(snapshot: Reclamation, reason: string): boolean {
	const matching = snapshot.closeEvents.filter((e) => e.reason === reason);
	return (
		snapshot.sessionsActive === 0 &&
		snapshot.sessionTasksActive === 0 &&
		snapshot.streamTasksActive === 0 &&
		matching.length === 1 &&
		matching[0]?.code === 0
	);
}

export function reclaimed(snapshot: Reclamation, reasons: string[]): boolean {
	return (
		reasons.length === 8 &&
		new Set(reasons).size === 8 &&
		reasons.every((reason) => cycleReclaimed(snapshot, reason))
	);
}

export async function reconnectCycles(
	reasons: string[],
	connectAndClose: (reason: string) => Promise<void>,
	waitForRelease: (reason: string) => Promise<void>,
): Promise<number> {
	let completed = 0;
	for (const reason of reasons) {
		await connectAndClose(reason);
		await waitForRelease(reason);
		completed++;
	}
	return completed;
}
