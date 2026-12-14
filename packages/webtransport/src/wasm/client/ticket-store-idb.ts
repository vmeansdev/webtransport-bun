import type { TicketStoreHost } from "../endpoint/endpoint.js";

// Minimal local shapes for the subset of the browser IndexedDB API used
// below. Declared locally (rather than relying on the DOM lib, which this
// package's tsconfig omits so the wasm bundle stays free of `window`/`document`
// globals) so this file type-checks under both Bun/Node and browser builds.
type IDBRequestLike<T> = {
	result: T;
	error: Error | null;
	onsuccess: (() => void) | null;
	onerror: (() => void) | null;
};
type IDBObjectStoreLike = {
	get(key: string): IDBRequestLike<Uint8Array | undefined>;
	put(value: Uint8Array, key: string): void;
	delete(key: string): void;
};
type IDBTransactionLike = {
	objectStore(name: string): IDBObjectStoreLike;
	error: Error | null;
	oncomplete: (() => void) | null;
	onerror: (() => void) | null;
	onabort: (() => void) | null;
};
type IDBDatabaseLike = {
	close(): void;
	onversionchange: (() => void) | null;
	objectStoreNames: { contains(name: string): boolean };
	createObjectStore(name: string): void;
	transaction(
		storeName: string,
		mode: "readonly" | "readwrite",
	): IDBTransactionLike;
};
type IDBOpenDBRequestLike = IDBRequestLike<IDBDatabaseLike> & {
	onupgradeneeded: (() => void) | null;
	onblocked: (() => void) | null;
};
type IDBFactoryLike = {
	open(name: string, version?: number): IDBOpenDBRequestLike;
};

/**
 * Browser/IWA IndexedDB TicketStoreHost. Requires global `indexedDB`.
 * Every operation settles: a failed open is not cached, and aborted or errored
 * transactions reject instead of leaving the caller pending.
 */
export class IndexedDBTicketStoreHost implements TicketStoreHost {
	private dbPromise: Promise<IDBDatabaseLike> | null = null;

	constructor(
		private readonly dbName = "webtransport-bun-tickets",
		private readonly storeName = "tickets",
	) {}

	private db(): Promise<IDBDatabaseLike> {
		if (this.dbPromise) return this.dbPromise;
		const factory = (globalThis as { indexedDB?: IDBFactoryLike }).indexedDB;
		if (!factory) {
			return Promise.reject(new Error("indexedDB is not available"));
		}
		const pending = new Promise<IDBDatabaseLike>((resolve, reject) => {
			const req = factory.open(this.dbName, 1);
			let abandoned = false;
			req.onupgradeneeded = () => {
				const db = req.result;
				if (!db.objectStoreNames.contains(this.storeName)) {
					db.createObjectStore(this.storeName);
				}
			};
			req.onsuccess = () => {
				const db = req.result;
				// A blocked request keeps running after the caller has been
				// rejected. Its eventual connection belongs to no caller.
				if (abandoned) {
					db.close();
					return;
				}
				// Another tab upgrading or deleting the database waits on this
				// connection; close it and reopen lazily on the next call.
				db.onversionchange = () => {
					db.close();
					if (this.dbPromise === pending) this.dbPromise = null;
				};
				resolve(db);
			};
			req.onerror = () =>
				reject(req.error ?? new Error("indexedDB open failed"));
			req.onblocked = () => {
				abandoned = true;
				reject(new Error("indexedDB open blocked"));
			};
		});
		this.dbPromise = pending;
		// A failed open must not poison the host for the process lifetime.
		pending.catch(() => {
			if (this.dbPromise === pending) this.dbPromise = null;
		});
		return pending;
	}

	/**
	 * Run one transaction and settle with `collect()` once it commits. Rejects on
	 * transaction error and abort (quota, eviction) and on a synchronous failure
	 * to start it (e.g. the connection was closed by a versionchange).
	 */
	private async run<T>(
		mode: "readonly" | "readwrite",
		failure: string,
		body: (store: IDBObjectStoreLike) => () => T,
	): Promise<T> {
		const db = await this.db();
		return new Promise<T>((resolve, reject) => {
			try {
				const tx = db.transaction(this.storeName, mode);
				const collect = body(tx.objectStore(this.storeName));
				tx.oncomplete = () => resolve(collect());
				tx.onerror = () => reject(tx.error ?? new Error(failure));
				tx.onabort = () =>
					reject(tx.error ?? new DOMException(failure, "AbortError"));
			} catch (error) {
				reject(error);
			}
		});
	}

	async get(key: string): Promise<Uint8Array | null> {
		return this.run("readonly", "indexedDB ticket read failed", (store) => {
			const req = store.get(key);
			return () => {
				const value = req.result;
				return value instanceof Uint8Array ? new Uint8Array(value) : null;
			};
		});
	}

	async put(key: string, ticket: Uint8Array): Promise<void> {
		// Opening the database can yield before IndexedDB clones the value.
		const snapshot = new Uint8Array(ticket);
		return this.run("readwrite", "indexedDB ticket write failed", (store) => {
			store.put(snapshot, key);
			return () => undefined;
		});
	}

	/**
	 * Read and remove one ticket in a single readwrite transaction. Reading
	 * through the public `get()` first would commit that read before the delete,
	 * letting a concurrent `take()` observe the same ticket and replay it.
	 */
	async take(key: string): Promise<Uint8Array | null> {
		return this.run("readwrite", "indexedDB ticket take failed", (store) => {
			const req = store.get(key);
			let taken: Uint8Array | null = null;
			req.onsuccess = () => {
				const value = req.result;
				if (value === undefined) return;
				if (!(value instanceof Uint8Array)) {
					// Corrupt or legacy-shaped row: evict it rather than leaving a
					// permanent tombstone that disables 0-RTT for this authority.
					store.delete(key);
					return;
				}
				taken = new Uint8Array(value);
				store.delete(key);
			};
			return () => taken;
		});
	}
}
