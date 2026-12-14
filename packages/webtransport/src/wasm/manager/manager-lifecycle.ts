import type { TicketStoreHost, WasmEndpoint } from "../endpoint/endpoint.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import type { ManagerReservationBook } from "./manager-reservations.js";
import type { ManagerSessions } from "./manager-sessions.js";
import type { ManagerStreamRegistry } from "./manager-streams.js";
import {
	closeManagerResources,
	dumpManagerTickets,
	hydrateManagerTickets,
	persistManagerTicketsOnClose,
} from "./manager-tls.js";
import type { WasmNormalizedEndpointOptions } from "../options-defaults.js";

export interface ManagerLifecycleHost {
	readonly endpoint: WasmEndpoint;
	readonly options: WasmNormalizedEndpointOptions;
	readonly ticketStore: TicketStoreHost | null;
	readonly sessionBook: ManagerSessions;
	readonly streamRegistry: ManagerStreamRegistry;
	readonly reservations: ManagerReservationBook;
	emitLog(type: string, fields?: Record<string, unknown>): void;
	_reportResourceError(error: unknown): void;
	_rejectDatagramWaiters(): void;
}

/** Ticket persistence, transport ownership and teardown of one endpoint. */
export class ManagerLifecycle {
	private closePromise: Promise<void> | null = null;

	get closeStarted(): boolean {
		return this.closePromise !== null;
	}
	private ownedTransport: UdpTransport | null = null;
	private lastAuthority: string | null = null;
	private readonly closeListeners = new Set<() => void>();

	constructor(private readonly host: ManagerLifecycleHost) {}

	onClosed(listener: () => void): void {
		if (this.closeStarted) listener();
		else this.closeListeners.add(listener);
	}

	ownTransport(udp: UdpTransport): void {
		this.ownedTransport = udp;
	}

	rememberAuthority(authority: string): void {
		this.lastAuthority = authority;
	}

	async hydrateTickets(authority: string): Promise<boolean> {
		this.lastAuthority = authority;
		return hydrateManagerTickets({
			endpoint: this.host.endpoint,
			ticketStore: this.host.ticketStore,
			options: this.host.options,
			authority,
			emitLog: (type, fields) => this.host.emitLog(type, fields),
			reportResourceError: (err) => this.host._reportResourceError(err),
		});
	}

	async dumpTickets(authority: string): Promise<boolean> {
		return dumpManagerTickets({
			endpoint: this.host.endpoint,
			ticketStore: this.host.ticketStore,
			options: this.host.options,
			authority,
		});
	}

	close(): Promise<void> {
		if (this.closePromise) return this.closePromise;
		// Store the promise before ticketStore.put, logging or close callbacks
		// can reenter. Endpoint teardown still runs in this turn.
		let finish!: (result: Promise<void>) => void;
		this.closePromise = new Promise<void>((resolve) => {
			finish = resolve;
		});
		this.closePromise.catch(() => {});
		finish(this.finishClose());
		return this.closePromise;
	}

	private reportCloseError(error: unknown): void {
		try {
			this.host._reportResourceError(error);
		} catch {
			// A reporting hook cannot replace the original close error.
		}
	}

	private async finishClose(): Promise<void> {
		const authority = this.lastAuthority;
		const persisted = persistManagerTicketsOnClose({
			ticketStore: this.host.ticketStore,
			options: this.host.options,
			lastAuthority: authority,
			dumpTickets: (auth) => this.dumpTickets(auth),
			emitLog: (t, f) => this.host.emitLog(t, f),
			reportResourceError: (err) => this.reportCloseError(err),
		});
		this.host.emitLog("endpoint_close", { authority });
		const reservations = this.host.reservations;
		const released = closeManagerResources({
			endpoint: this.host.endpoint,
			sessions: this.host.sessionBook.sessions,
			streams: this.host.streamRegistry.streams,
			streamSessionIds: this.host.streamRegistry.owners,
			liveClientConns: this.host.sessionBook.liveClientConns,
			hostReservations: reservations.hostReservations,
			rejectDatagramWaiters: () => this.host._rejectDatagramWaiters(),
			closeListeners: this.closeListeners,
			takeOwnedTransport: () => {
				const transport = this.ownedTransport;
				this.ownedTransport = null;
				return transport;
			},
			captureSnapshot: () => {
				reservations.closeResourceSnapshot ??=
					reservations._currentResourceSnapshot();
			},
			reportError: (err) => this.host._reportResourceError(err),
		});
		const [transport, tickets] = await Promise.allSettled([
			released,
			persisted,
		]);
		if (transport.status === "rejected") {
			this.reportCloseError(transport.reason);
			throw transport.reason;
		}
		if (tickets.status === "rejected") throw tickets.reason;
	}
}
