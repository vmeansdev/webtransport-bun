/** Iterable weak registrations. Each registration has its own removal token. */
export class WeakRefSet<T extends object> {
	readonly #refs = new Set<WeakRef<T>>();
	#collected?: FinalizationRegistry<WeakRef<T>>;

	add(target: T): WeakRef<T> {
		const ref = new WeakRef(target);
		this.#collected ??= new FinalizationRegistry(
			this.#refs.delete.bind(this.#refs),
		);
		this.#collected.register(target, ref, ref);
		this.#refs.add(ref);
		return ref;
	}

	delete(ref: WeakRef<T>): void {
		if (this.#refs.delete(ref)) this.#collected?.unregister(ref);
	}

	clear(): void {
		for (const ref of this.#refs) this.#collected?.unregister(ref);
		this.#refs.clear();
	}

	get size(): number {
		return this.#refs.size;
	}

	[Symbol.iterator](): IterableIterator<WeakRef<T>> {
		return this.#refs.values();
	}
}
