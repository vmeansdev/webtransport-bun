// Direct Sockets UDPSocket adapter implementing UdpTransport.
//
// Available only in a Chromium Isolated Web App with the `direct-sockets`
// permission. Not runnable under Bun/Node (no UDPSocket); typed structurally so
// the package builds everywhere and the adapter activates only in the browser.
//
// Multi-client: bound server mode surfaces each packet's real remote address to
// onPacket and routes sends to the destination the wasm endpoint chose, so a
// single bound socket serves many clients.

import {
	getUDPSocket,
	releaseSocketStream,
	type UDPSocketLike,
	type UDPMessage,
} from "./direct-sockets-socket.js";
import { boundedUdpClose, UDP_CLOSE_TIMEOUT_MS } from "./udp-close.js";
import type { UdpAddr, UdpTransport } from "./wasm-relay.js";

/** Hard overload boundaries for the Direct Sockets writable FIFO. */
export const DIRECT_SOCKETS_MAX_PENDING_WRITES = 256;
export const DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES = 4 * 1024 * 1024;

type PendingWrite = {
	message: UDPMessage;
	bytes: number;
};

export class DirectSocketsUdpTransport implements UdpTransport {
	private cb: ((data: Uint8Array, source: UdpAddr) => void) | null = null;
	private writer: WritableStreamDefaultWriter<UDPMessage> | null = null;
	private writableCb: (() => void) | null = null;
	private readonly pendingWrites: PendingWrite[] = [];
	private pendingBytes = 0;
	private droppedWrites = 0;
	private draining = false;
	private onDrained: (() => void) | null = null;
	private closing: Promise<void> | null = null;
	private socketReleased = false;
	// Structural type: avoids DOM-vs-node ReadableStreamDefaultReader lib clashes.
	private reader: {
		read(): Promise<{ value?: UDPMessage; done: boolean }>;
		cancel(reason?: unknown): Promise<void>;
		releaseLock(): void;
	} | null = null;
	private connected: boolean;
	private serverAddress?: string;
	private serverPort?: number;
	private closed = false;
	private boundPort?: number;

	/** Bound port reported by the socket; unset in client (connected) mode. */
	get localPort(): number | undefined {
		return this.boundPort;
	}

	/** Number of datagrams queued or currently awaiting writable settlement. */
	get pendingWriteCount(): number {
		return this.pendingWrites.length;
	}

	/** Bytes queued or currently awaiting writable settlement. */
	get pendingWriteBytes(): number {
		return this.pendingBytes;
	}

	/** Datagrams rejected at the declared hard queue boundary or by the writer. */
	get droppedWriteCount(): number {
		return this.droppedWrites;
	}

	private constructor(
		private socket: UDPSocketLike,
		connected: boolean,
		serverAddress?: string,
		serverPort?: number,
	) {
		this.connected = connected;
		this.serverAddress = serverAddress;
		this.serverPort = serverPort;
		socket.closed?.then(
			() => {
				this.socketReleased = true;
			},
			() => {},
		);
	}

	/** Client: connected-mode socket toward a fixed server. */
	static async connect(
		remoteAddress: string,
		remotePort: number,
	): Promise<DirectSocketsUdpTransport> {
		const Ctor = getUDPSocket();
		const socket = new Ctor({ remoteAddress, remotePort });
		const t = new DirectSocketsUdpTransport(
			socket,
			true,
			remoteAddress,
			remotePort,
		);
		await t.start();
		return t;
	}

	/**
	 * Server: bound-mode socket listening on a local address/port.
	 *
	 * Port 0 means "let the OS pick". The WICG spec rejects an explicit
	 * `localPort: 0` with a TypeError, so the field is omitted instead; the real
	 * port comes back on `openInfo.localPort` and is surfaced as `localPort`.
	 */
	static async bind(
		localAddress: string,
		localPort: number,
	): Promise<DirectSocketsUdpTransport> {
		const Ctor = getUDPSocket();
		const socket = new Ctor(
			localPort === 0 ? { localAddress } : { localAddress, localPort },
		);
		const t = new DirectSocketsUdpTransport(socket, false);
		await t.start();
		return t;
	}

	private async start(): Promise<void> {
		const info = await this.socket.opened;
		if (!this.connected) this.boundPort = info.localPort;
		this.writer = info.writable.getWriter();
		void this.readLoop(info.readable);
	}

	private async readLoop(readable: ReadableStream<UDPMessage>): Promise<void> {
		const reader = readable.getReader();
		this.reader = reader;
		try {
			while (!this.closed) {
				const { value, done } = await reader.read();
				if (done) break;
				if (!value) continue;
				// Connected mode: all packets are from the fixed server. Bound
				// mode: surface each packet's real remote so the endpoint routes.
				const source: UdpAddr = this.connected
					? {
							address: this.serverAddress ?? "",
							port: this.serverPort ?? 0,
						}
					: {
							address: value.remoteAddress ?? "",
							port: value.remotePort ?? 0,
						};
				this.cb?.(value.data, source);
			}
		} catch {
			// socket closed/errored; stop the loop.
		} finally {
			try {
				reader.releaseLock();
			} catch {
				// reader already released by close()'s cancel()
			}
			this.reader = null;
		}
	}

	send(data: Uint8Array, dest: UdpAddr): void {
		if (this.closing || !this.writer) return;
		// Connected sockets target the fixed server; bound sockets route to the
		// destination the wasm endpoint chose for the packet.
		const msg: UDPMessage = this.connected
			? { data: new Uint8Array(data) }
			: {
					data: new Uint8Array(data),
					remoteAddress: dest.address,
					remotePort: dest.port,
				};
		if (
			this.pendingWrites.length >= DIRECT_SOCKETS_MAX_PENDING_WRITES ||
			this.pendingBytes + msg.data.byteLength >
				DIRECT_SOCKETS_MAX_PENDING_WRITE_BYTES
		) {
			this.droppedWrites += 1;
			return;
		}
		this.pendingWrites.push({ message: msg, bytes: msg.data.byteLength });
		this.pendingBytes += msg.data.byteLength;
		this.startDrain();
	}

	onPacket(cb: (data: Uint8Array, source: UdpAddr) => void): void {
		this.cb = cb;
	}

	onWritable(cb: () => void): void {
		this.writableCb = cb;
	}

	private startDrain(): void {
		if (this.draining || this.closed) return;
		this.draining = true;
		void this.drainWrites().catch(() => {
			// All expected writer failures are handled per packet in drainWrites.
			// Keep a defensive catch here so a browser-specific writer cannot
			// create an unhandled rejection in the Direct Sockets adapter.
		});
	}

	private async drainWrites(): Promise<void> {
		try {
			while (!this.closed && this.writer && this.pendingWrites.length > 0) {
				const pending = this.pendingWrites[0];
				if (!pending) break;
				const writer = this.writer;
				try {
					if (writer.desiredSize !== null && writer.desiredSize <= 0) {
						await writer.ready;
						if (this.closed) break;
					}
					await writer.write(pending.message);
				} catch {
					if (this.pendingWrites[0] === pending) this.droppedWrites += 1;
				} finally {
					if (this.pendingWrites[0] === pending) {
						this.pendingWrites.shift();
						this.pendingBytes -= pending.bytes;
					}
					this.writableCb?.();
				}
			}
		} finally {
			this.draining = false;
			if (this.pendingWrites.length === 0) this.onDrained?.();
			this.writableCb?.();
			if (!this.closed && this.pendingWrites.length > 0) {
				this.startDrain();
			}
		}
	}

	close(options?: { drain?: boolean }): Promise<void> {
		this.closing ??= boundedUdpClose(
			() =>
				Promise.resolve().then(() => this.shutdown(options?.drain === true)),
			UDP_CLOSE_TIMEOUT_MS,
			"Direct Sockets close",
		);
		return this.closing;
	}

	private async shutdown(drain: boolean): Promise<void> {
		let drainError: unknown;
		if (drain && this.pendingWrites.length > 0) {
			try {
				await boundedUdpClose(
					() =>
						new Promise<void>((resolve) => {
							this.onDrained = resolve;
						}),
					1_000,
					"Direct Sockets write drain",
				);
			} catch (error) {
				drainError = error;
			} finally {
				this.onDrained = null;
			}
		}
		this.closed = true;
		this.droppedWrites += this.pendingWrites.length;
		this.pendingWrites.length = 0;
		this.pendingBytes = 0;
		const reader = this.reader;
		const writer = this.writer;
		this.writer = null;
		releaseSocketStream(
			() => reader?.cancel(),
			() => reader?.releaseLock(),
		);
		releaseSocketStream(
			() => writer?.abort(),
			() => writer?.releaseLock(),
		);
		try {
			await this.socket.close();
		} catch (error) {
			if (!this.socketReleased) throw error;
		}
		if (drainError) throw drainError;
	}
}
