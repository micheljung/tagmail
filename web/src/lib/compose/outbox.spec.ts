import { describe, expect, it, vi } from 'vitest';
import type { OutboxItemDto } from '../transport';
import { Outbox, type OutboxApi } from './outbox.svelte';

function item(patch: Partial<OutboxItemDto>): OutboxItemDto {
	return {
		id: 7,
		opId: 'send-1',
		accountId: 1,
		draftId: 3,
		subject: 'Hi',
		to: [],
		status: 'queued',
		attempts: 0,
		error: null,
		createdAt: 1,
		sentAt: null,
		...patch
	};
}

function setup(rows: OutboxItemDto[]) {
	const shown: { text: string; actions: string[] }[] = [];
	const retryOutbox = vi.fn((id: number) => Promise.resolve(item({ id, status: 'queued' })));
	const cancelOutbox = vi.fn((id: number) => Promise.resolve(item({ id })));
	const api: OutboxApi = {
		send: (body: { opId: string }) => Promise.resolve({ opId: body.opId, status: 'queued' }),
		outbox: () => Promise.resolve(rows),
		cancelOutbox,
		retryOutbox
	};
	const outbox = new Outbox(
		api,
		{
			show: (text, o = {}) => shown.push({ text, actions: (o.actions ?? []).map((a) => a.label) }),
			dismissKey: () => {}
		},
		() => {},
		() => 'send-1'
	);
	const event = (kind: 'upsert' | 'delete', payload: unknown) =>
		outbox.changes({
			changes: [{ seq: 1, entity: 'outbox', id: 7, op: { kind }, payload }],
			next: 'e:1',
			more: false
		});
	return { outbox, retryOutbox, cancelOutbox, shown, event };
}

describe('Outbox', () => {
	it('learns the item id after sending and follows its events to sent', async () => {
		const { outbox, shown, event } = setup([item({})]);
		await outbox.send(3, 'Hi');
		expect(outbox.items[0]).toMatchObject({ id: 7, status: 'queued' });
		expect(shown.at(-1)).toEqual({ text: 'Sending…', actions: ['Cancel'] });
		event('upsert', { status: 'sending' });
		event('upsert', { status: 'sent' });
		expect(outbox.items).toEqual([]);
		expect(shown.at(-1)?.text).toBe('Message sent');
	});

	it('offers Retry on failure and retries through the outbox endpoint', async () => {
		const { outbox, retryOutbox, shown, event } = setup([item({})]);
		await outbox.send(3, 'Hi');
		event('upsert', { status: 'failed', error: 'SMTP 554' });
		expect(outbox.failed).toMatchObject([{ error: 'SMTP 554' }]);
		expect(shown.at(-1)).toEqual({
			text: "Couldn't send “Hi”",
			actions: ['Retry']
		});
		await outbox.retry(outbox.failed[0]);
		expect(retryOutbox).toHaveBeenCalledWith(7);
		expect(outbox.failed).toEqual([]);
	});

	it('asks before resending a message the server may have delivered', async () => {
		const { outbox, shown, event } = setup([item({})]);
		await outbox.send(3, 'Hi');
		event('upsert', { status: 'unknown', error: 'timed out' });
		expect(outbox.failed).toMatchObject([{ status: 'unknown', error: 'timed out' }]);
		expect(shown.at(-1)).toEqual({ text: '“Hi” may not have been sent', actions: ['Retry'] });
	});

	it('cancels a stuck send on the server, so no device sends it later', async () => {
		const { outbox, event, cancelOutbox } = setup([item({})]);
		await outbox.send(3, 'Hi');
		event('upsert', { status: 'unknown', error: 'timed out' });
		await outbox.cancel(outbox.failed[0]);
		expect(cancelOutbox).toHaveBeenCalledWith(7);
		expect(outbox.items).toEqual([]);
	});

	it('joins a running load, or fetches again after it when asked for fresh rows', async () => {
		const answers: ((rows: OutboxItemDto[]) => void)[] = [];
		const outbox = new Outbox(
			{
				send: () => Promise.reject(new Error('unused')),
				outbox: () => new Promise((resolve) => answers.push(resolve)),
				cancelOutbox: () => Promise.reject(new Error('unused')),
				retryOutbox: () => Promise.reject(new Error('unused'))
			},
			{ show: () => 0, dismissKey: () => {} },
			() => {},
			() => 'send-1'
		);
		const first = outbox.load();
		void outbox.load();
		const fresh = outbox.load(true);
		expect(answers).toHaveLength(1);
		answers[0]([]);
		await first;
		await vi.waitFor(() => expect(answers).toHaveLength(2));
		answers[1]([item({ status: 'failed', error: 'SMTP 554' })]);
		await fresh;
		expect(outbox.failed).toMatchObject([{ opId: 'send-1' }]);
	});

	it('restores unsent items from an earlier visit', async () => {
		const { outbox } = setup([
			item({ status: 'failed', error: 'x' }),
			item({ id: 8, opId: 'o', status: 'sent' })
		]);
		await outbox.load();
		expect(outbox.items.map((i) => i.id)).toEqual([7]);
	});
});
