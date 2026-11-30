import type { ApiTransport } from '@tagmail/api-types';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Api } from '../transport/api';
import { FolderSettingsStore, SHOW_HIDDEN_CACHE_KEY } from './folderSettings.svelte';

interface Server {
	showHidden: boolean;
	failPatch?: boolean;
	offline?: boolean;
	patches: unknown[];
	/** Holds the PATCH answer until called. */
	release?: () => void;
	gate?: boolean;
}

function store(server: Server, toasts: string[]) {
	const transport: ApiTransport = {
		request: async (path, init) => {
			expect(path).toBe('/api/settings/folders');
			if (server.offline) throw new TypeError('offline');
			if (init?.method === 'PATCH') {
				server.patches.push(JSON.parse(init.body as string));
				if (server.gate) await new Promise<void>((r) => (server.release = r));
				if (server.failPatch) {
					return new Response(JSON.stringify({ error: 'internal', message: 'disk full' }), {
						status: 500
					});
				}
				server.showHidden = (server.patches.at(-1) as { showHidden: boolean }).showHidden;
			}
			return new Response(JSON.stringify({ showHidden: server.showHidden }));
		},
		events: () => () => {}
	};
	return new FolderSettingsStore(new Api(transport), (text) => toasts.push(text));
}

describe('FolderSettingsStore', () => {
	let storage: Map<string, string>;

	beforeEach(() => {
		storage = new Map();
		vi.stubGlobal('localStorage', {
			getItem: (k: string) => storage.get(k) ?? null,
			setItem: (k: string, v: string) => void storage.set(k, v),
			removeItem: (k: string) => void storage.delete(k)
		});
	});

	afterEach(() => {
		vi.unstubAllGlobals();
	});

	it('loads the server value and caches it for offline starts', async () => {
		const settings = store({ showHidden: true, patches: [] }, []);
		expect(settings.showHidden).toBe(false);
		await settings.load();
		expect(settings.showHidden).toBe(true);
		expect(settings.loaded).toBe(true);
		expect(storage.get(SHOW_HIDDEN_CACHE_KEY)).toBe('1');

		const offline = store({ showHidden: false, offline: true, patches: [] }, []);
		expect(offline.showHidden).toBe(true);
		await offline.load();
		expect(offline.showHidden).toBe(true);
	});

	it('shows a change before the server answers', async () => {
		const server: Server = { showHidden: false, patches: [], gate: true };
		const toasts: string[] = [];
		const settings = store(server, toasts);
		await settings.load();
		const write = settings.setShowHidden(true);
		expect(settings.showHidden).toBe(true);
		await vi.waitFor(() => expect(server.release).toBeDefined());
		server.release!();
		await write;
		expect(server.patches).toEqual([{ showHidden: true }]);
		expect(settings.showHidden).toBe(true);
		expect(storage.get(SHOW_HIDDEN_CACHE_KEY)).toBe('1');
		expect(toasts).toEqual([]);
	});

	it('rolls back and toasts when the server refuses the change', async () => {
		const server: Server = { showHidden: false, patches: [], failPatch: true };
		const toasts: string[] = [];
		const settings = store(server, toasts);
		await settings.load();
		await settings.setShowHidden(true);
		expect(server.patches).toEqual([{ showHidden: true }]);
		expect(settings.showHidden).toBe(false);
		expect(storage.has(SHOW_HIDDEN_CACHE_KEY)).toBe(false);
		expect(toasts).toEqual(["Couldn't save “Show hidden folders”: disk full"]);
	});
});
