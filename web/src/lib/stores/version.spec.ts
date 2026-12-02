import { describe, expect, it, vi } from 'vitest';
import type { VersionDto } from '@tagmail/api-types';

const dto: VersionDto = {
	api: { major: 1, minor: 4 },
	minClient: { major: 1, minor: 0 },
	server: '0.6.0',
	features: []
};

async function fresh() {
	vi.resetModules();
	return (await import('./version.svelte')).version;
}

describe('version store', () => {
	it('keeps the server version and fetches only once', async () => {
		const version = await fresh();
		const fetchVersion = vi.fn().mockResolvedValue(dto);
		await version.load(fetchVersion);
		await version.load(fetchVersion);
		expect(version.info?.server).toBe('0.6.0');
		expect(fetchVersion).toHaveBeenCalledTimes(1);
	});

	it('stays empty on failure and retries next time', async () => {
		const version = await fresh();
		await version.load(() => Promise.reject(new Error('offline')));
		expect(version.info).toBeNull();
		await version.load(() => Promise.resolve(dto));
		expect(version.info?.server).toBe('0.6.0');
	});
});
