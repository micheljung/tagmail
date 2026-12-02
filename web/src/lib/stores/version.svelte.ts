import type { VersionDto } from '@tagmail/api-types';

class VersionStore {
	info = $state<VersionDto | null>(null);
	#started = false;

	/** Fetches `/api/version` once; a failure leaves the version hidden. */
	async load(fetchVersion: () => Promise<VersionDto>): Promise<void> {
		if (this.#started) return;
		this.#started = true;
		try {
			this.info = await fetchVersion();
		} catch {
			this.#started = false;
		}
	}
}

export const version = new VersionStore();
