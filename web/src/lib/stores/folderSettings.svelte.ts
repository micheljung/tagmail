import type { Api } from '../transport';

/** Offline copy of the server's value, never a preference of its own. */
export const SHOW_HIDDEN_CACHE_KEY = 'tagmail.cache.showHiddenFolders';

function readCache(): boolean {
	try {
		return localStorage.getItem(SHOW_HIDDEN_CACHE_KEY) === '1';
	} catch {
		return false;
	}
}

function writeCache(value: boolean): void {
	try {
		// Absent means off, as on the server.
		if (value) localStorage.setItem(SHOW_HIDDEN_CACHE_KEY, '1');
		else localStorage.removeItem(SHOW_HIDDEN_CACHE_KEY);
	} catch {
		// Storage can be unavailable (private mode); the server keeps the value.
	}
}

/**
 * "Show hidden folders", stored on the server (`/api/settings/folders`) so
 * every device sees the same tree. Changes show at once and roll back with
 * a toast when the server refuses them.
 */
export class FolderSettingsStore {
	showHidden = $state(false);
	loaded = $state(false);

	readonly #api: Api;
	readonly #notify: (text: string) => void;

	constructor(api: Api, notify: (text: string) => void) {
		this.#api = api;
		this.#notify = notify;
		this.showHidden = readCache();
	}

	async load(): Promise<void> {
		try {
			const settings = await this.#api.folderSettings();
			this.showHidden = settings.showHidden;
			writeCache(settings.showHidden);
		} catch {
			// Offline: the cached server value stays.
		} finally {
			this.loaded = true;
		}
	}

	async setShowHidden(value: boolean): Promise<void> {
		const before = this.showHidden;
		this.showHidden = value;
		try {
			const settings = await this.#api.updateFolderSettings({ showHidden: value });
			this.showHidden = settings.showHidden;
			writeCache(settings.showHidden);
		} catch (e) {
			this.showHidden = before;
			const reason = e instanceof Error ? e.message : String(e);
			this.#notify(`Couldn't save “Show hidden folders”: ${reason}`);
		}
	}
}
