export interface UDPMessage {
	data: Uint8Array;
	remoteAddress?: string;
	remotePort?: number;
}
interface UDPSocketOpenInfo {
	readable: ReadableStream<UDPMessage>;
	writable: WritableStream<UDPMessage>;
	localAddress?: string;
	localPort?: number;
}
export interface UDPSocketLike {
	opened: Promise<UDPSocketOpenInfo>;
	closed?: Promise<void>;
	close(): Promise<void>;
}
type UDPSocketCtor = new (options: Record<string, unknown>) => UDPSocketLike;

// Direct Sockets rejects socket.close() while a stream is locked. Initiate
// cancel/abort and release the lock without waiting for a stalled sink.
export function releaseSocketStream(
	end: () => Promise<void> | undefined,
	unlock: () => void,
): void {
	try {
		end()?.catch(() => {});
	} catch {
		/* already closed */
	}
	try {
		unlock();
	} catch {
		/* already released; socket.close verifies release */
	}
}

export function getUDPSocket(): UDPSocketCtor {
	const ctor = (globalThis as { UDPSocket?: UDPSocketCtor }).UDPSocket;
	if (!ctor) {
		throw new Error(
			"UDPSocket is unavailable: Direct Sockets requires a Chromium Isolated Web App with the direct-sockets permission",
		);
	}
	return ctor;
}
