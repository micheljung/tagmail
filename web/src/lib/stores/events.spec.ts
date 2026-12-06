import type { ApiEvent, ApiTransport } from '@tagmail/api-types';
import { describe, expect, it, vi } from 'vitest';
import { EventHub } from './events.svelte';

function setup() {
	const streams: { since: string | undefined; push: (e: ApiEvent) => void }[] = [];
	const transport: ApiTransport = {
		request: () => Promise.resolve(new Response('{}', { status: 404 })),
		events(since, onEvent) {
			streams.push({ since, push: onEvent });
			return () => {};
		}
	};
	const hub = new EventHub(transport);
	const listener = {
		changes: vi.fn(),
		reset: vi.fn(() => Promise.resolve(undefined)),
		resync: vi.fn<() => void>()
	};
	hub.subscribe(listener);
	return { hub, listener, streams };
}

describe('EventHub', () => {
	it('resyncs on each open of a stream started without a cursor until a change arrives', () => {
		const { hub, listener, streams } = setup();
		hub.start(undefined);
		expect(listener.resync).not.toHaveBeenCalled();
		streams[0].push({ type: 'open' });
		expect(listener.resync).toHaveBeenCalledTimes(1);
		// A reconnect before any change has no `Last-Event-ID`: it starts at the head again.
		streams[0].push({ type: 'open' });
		expect(listener.resync).toHaveBeenCalledTimes(2);
		const page = { changes: [], next: '00000000000000aa:4', more: false };
		streams[0].push({ type: 'changes', id: page.next, data: page });
		expect(listener.changes).toHaveBeenCalledWith(page);
		streams[0].push({ type: 'open' });
		expect(listener.resync).toHaveBeenCalledTimes(2);
	});

	it('does not resync a stream started from a cursor', () => {
		const { hub, listener, streams } = setup();
		hub.start('00000000000000aa:3');
		streams[0].push({ type: 'open' });
		expect(listener.resync).not.toHaveBeenCalled();
	});

	it('tolerates listeners without resync', () => {
		const { hub, streams } = setup();
		const plain = { changes: vi.fn(), reset: () => Promise.resolve(undefined) };
		hub.subscribe(plain);
		hub.start(undefined);
		expect(() => streams[0].push({ type: 'open' })).not.toThrow();
		expect(plain.changes).not.toHaveBeenCalled();
	});

	it('starts again without a cursor after a reset, and resyncs on its open', async () => {
		const { hub, listener, streams } = setup();
		hub.start('00000000000000aa:3');
		streams[0].push({ type: 'reset', data: { error: 'gone', message: 'reload' } });
		expect(hub.connected).toBe(false);
		await vi.waitFor(() => expect(streams).toHaveLength(2));
		expect(listener.reset).toHaveBeenCalledTimes(1);
		expect(streams[1].since).toBeUndefined();
		streams[1].push({ type: 'open' });
		expect(listener.resync).toHaveBeenCalledTimes(1);
	});
});
