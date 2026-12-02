import type { ApiTransport, ChangesDto, ContactDto } from '@tagmail/api-types';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Api } from '../transport/api';
import { ContactsStore } from './contacts.svelte';

function contact(id: number, name: string, extra: Partial<ContactDto> = {}): ContactDto {
	return {
		id,
		uid: `u${id}`,
		name,
		displayName: name,
		given: null,
		family: null,
		org: null,
		title: null,
		notes: null,
		birthday: null,
		favorite: false,
		emails: [],
		phones: [],
		addresses: [],
		createdAt: 0,
		updatedAt: 0,
		...extra
	};
}

interface Call {
	method: string;
	path: string;
	body: unknown;
	keepalive: boolean;
	answer(status: number, body?: unknown): void;
}

/** A transport whose requests wait until the test answers them. */
function harness() {
	const calls: Call[] = [];
	const transport: ApiTransport = {
		request: (path, init) =>
			new Promise<Response>((resolve) => {
				calls.push({
					method: init?.method ?? 'GET',
					path,
					body: init?.body ? JSON.parse(init.body as string) : undefined,
					keepalive: init?.keepalive ?? false,
					answer: (status, body) =>
						resolve(
							new Response(body === undefined ? null : JSON.stringify(body), {
								status
							})
						)
				});
			}),
		events: () => () => {}
	};
	const store = new ContactsStore(new Api(transport));
	const last = () => calls[calls.length - 1];
	return { store, calls, last };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

function page(...changes: ChangesDto['changes']): ChangesDto {
	return { next: 'x', more: false, changes };
}

const upsert = (c: ContactDto, seq = 1): ChangesDto['changes'][number] => ({
	seq,
	entity: 'contact',
	id: c.id,
	op: { kind: 'upsert' },
	payload: c
});

const gone = (id: number, seq = 1): ChangesDto['changes'][number] => ({
	seq,
	entity: 'contact',
	id,
	op: { kind: 'delete' },
	payload: null
});

async function loaded(list: ContactDto[]) {
	const h = harness();
	const loading = h.store.ensure();
	h.last().answer(200, { contacts: list });
	await loading;
	return h;
}

describe('ContactsStore', () => {
	it('loads once and finds a contact by any of its addresses', async () => {
		const h = harness();
		const ana = contact(1, 'Ana', { emails: [{ value: 'Ana@Sousa.family' }, { value: 'a@b.ch' }] });
		expect(h.store.byEmail('ana@sousa.family')).toBeUndefined();
		const again = h.store.ensure();
		expect(h.calls).toHaveLength(1);
		h.last().answer(200, { contacts: [ana] });
		await again;
		await h.store.ensure();
		expect(h.calls).toHaveLength(1);
		expect(h.store.byEmail('ANA@sousa.FAMILY')?.id).toBe(1);
		expect(h.store.named({ name: 'x', email: 'a@b.ch' })).toEqual({ name: 'Ana', email: 'a@b.ch' });
		expect(h.store.named(null)).toBeNull();
	});

	it('replays feed pages that arrive while the list loads', async () => {
		const h = harness();
		const loading = h.store.load();
		h.store.changes(page(upsert(contact(2, 'Cy')), gone(1, 2)));
		h.last().answer(200, { contacts: [contact(1, 'Ben')] });
		await loading;
		expect(h.store.contacts.map((c) => c.name)).toEqual(['Cy']);
	});

	it('drops a load answered after logout', async () => {
		const h = harness();
		const loading = h.store.load();
		h.store.clear();
		h.last().answer(200, { contacts: [contact(1, 'Ben')] });
		await loading;
		expect(h.store.loaded).toBe(false);
		expect(h.store.contacts).toEqual([]);
	});

	it('applies a feed page in one go, sorted', async () => {
		const h = await loaded([contact(1, 'Ben'), contact(2, 'Cy')]);
		h.store.changes(
			page(gone(2), upsert(contact(3, 'Al'), 2), {
				seq: 3,
				entity: 'thread',
				id: 1,
				op: { kind: 'upsert' },
				payload: null
			})
		);
		expect(h.store.contacts.map((c) => c.id)).toEqual([3, 1]);
	});

	it('shows an edit as the server will, and only the latest answer counts', async () => {
		const ben = contact(1, 'Ben', { org: 'Acme' });
		const h = await loaded([ben]);
		const first = h.store.update(1, { displayName: '', given: 'Benjamin', org: '' });
		expect(h.store.get(1)).toMatchObject({ displayName: null, org: null, name: 'Benjamin' });
		const firstCall = h.last();
		const second = h.store.update(1, { title: 'CEO' });
		const secondCall = h.last();
		// An echo of the first edit on the feed must not undo the second one on screen.
		h.store.changes(page(upsert({ ...ben, name: 'Benjamin', given: 'Benjamin' })));
		expect(h.store.get(1)?.title).toBe('CEO');
		secondCall.answer(200, { ...ben, name: 'Benjamin', title: 'CEO' });
		await second;
		firstCall.answer(200, { ...ben, name: 'Benjamin' });
		await first;
		expect(h.store.get(1)).toMatchObject({ name: 'Benjamin', title: 'CEO' });
	});

	it('puts back only the fields a failed edit changed', async () => {
		const h = await loaded([contact(1, 'Ben', { org: 'Acme' })]);
		const saving = h.store.update(1, { org: 'Other' });
		// Meanwhile the favorite changed elsewhere and was applied.
		h.store.changes(page(upsert(contact(1, 'Ben', { org: 'Other', favorite: true }))));
		h.last().answer(422, { error: 'invalid', message: 'nope' });
		await expect(saving).rejects.toMatchObject({ status: 422 });
		expect(h.store.get(1)).toMatchObject({ org: 'Acme' });
	});

	it('keeps a contact deleted while a change to it is still answered', async () => {
		const h = await loaded([contact(1, 'Ben')]);
		const saving = h.store.update(1, { favorite: true });
		h.store.changes(page(gone(1)));
		h.last().answer(200, contact(1, 'Ben', { favorite: true }));
		await saving;
		expect(h.store.contacts).toEqual([]);
	});

	describe('delete with undo', () => {
		beforeEach(() => {
			vi.useFakeTimers();
		});
		afterEach(() => {
			vi.useRealTimers();
		});

		it('deletes only once the undo time is over', async () => {
			const h = await loaded([contact(1, 'Ben')]);
			h.store.removeLater(1, 6000, () => {});
			expect(h.store.contacts).toEqual([]);
			expect(h.calls).toHaveLength(1);
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.last()).toMatchObject({ method: 'DELETE', path: '/api/contacts/1' });
		});

		it('undo brings the same contact back without a request', async () => {
			const h = await loaded([contact(1, 'Ben')]);
			const undo = h.store.removeLater(1, 6000, () => {});
			undo();
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls).toHaveLength(1);
			expect(h.store.get(1)?.uid).toBe('u1');
		});

		it('takes a 404 as done and restores on other failures', async () => {
			const h = await loaded([contact(1, 'Ben'), contact(2, 'Cy')]);
			const failed = vi.fn();
			h.store.removeLater(1, 10, failed);
			h.store.removeLater(2, 10, failed);
			await vi.advanceTimersByTimeAsync(10);
			const [one, two] = h.calls.slice(1);
			one.answer(404, { error: 'not_found', message: 'gone' });
			two.answer(503, { error: 'offline', message: 'offline' });
			await vi.advanceTimersByTimeAsync(0);
			expect(h.store.contacts.map((c) => c.id)).toEqual([2]);
			expect(failed).toHaveBeenCalledTimes(1);
		});

		it('a feed delete ends the wait; a load meanwhile keeps it hidden', async () => {
			const h = await loaded([contact(1, 'Ben'), contact(2, 'Cy')]);
			h.store.removeLater(1, 6000, () => {});
			h.store.removeLater(2, 6000, () => {});
			const reload = h.store.load();
			h.last().answer(200, { contacts: [contact(1, 'Ben'), contact(2, 'Cy')] });
			await reload;
			expect(h.store.contacts).toEqual([]);
			h.store.changes(page(gone(1)));
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls.filter((c) => c.method === 'DELETE').map((c) => c.path)).toEqual([
				'/api/contacts/2'
			]);
		});
	});

	it('creates and keeps the list sorted', async () => {
		const h = await loaded([contact(1, 'Ben')]);
		const creating = h.store.create({ displayName: 'Ana' });
		h.last().answer(201, contact(2, 'Ana'));
		await creating;
		await flush();
		expect(h.store.contacts.map((c) => c.name)).toEqual(['Ana', 'Ben']);
	});
});
