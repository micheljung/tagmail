import type { ApiErrorDto, ApiTransport, ChangesDto } from '@tagmail/api-types';

export interface ChangeListener {
	changes(page: ChangesDto): void;
	/** The cache was rebuilt: reload and resolve with the fresh cursor. */
	reset(error: ApiErrorDto): Promise<string | undefined>;
	/**
	 * The stream started at the server's head, so what this listener loaded
	 * before may miss changes: catch up.
	 */
	resync?(): void;
}

/**
 * One event stream for the whole app, fanned out to the open views. Started
 * from an index cursor, the server replays what followed it. Started without
 * one, the stream begins at the server's head once open, so the listeners
 * `resync` on each open until the stream has delivered a change. Resumes
 * via `Last-Event-ID` and restarts from a freshly loaded cursor after a reset.
 */
export class EventHub {
	readonly #transport: ApiTransport;
	readonly #listeners = new Set<ChangeListener>();
	#stop: (() => void) | null = null;

	constructor(transport: ApiTransport) {
		this.#transport = transport;
	}

	get running(): boolean {
		return this.#stop !== null;
	}

	subscribe(listener: ChangeListener): () => void {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	}

	start(since: string | undefined): void {
		if (this.#stop) return;
		// Until a change gives it a `Last-Event-ID`, a reconnect starts at the head again.
		let resync = since === undefined;
		this.#stop = this.#transport.events(since, (event) => {
			if (event.type === 'open') {
				if (resync) for (const l of this.#listeners) l.resync?.();
				return;
			}
			if (event.type === 'changes') {
				resync = false;
				for (const l of this.#listeners) l.changes(event.data);
				return;
			}
			this.#stop = null;
			void this.#reset(event.data);
		});
	}

	stop(): void {
		this.#stop?.();
		this.#stop = null;
	}

	async #reset(error: ApiErrorDto): Promise<void> {
		const cursors = await Promise.all([...this.#listeners].map((l) => l.reset(error)));
		const fresh = cursors.find((c) => c !== undefined);
		this.start(fresh);
	}
}
