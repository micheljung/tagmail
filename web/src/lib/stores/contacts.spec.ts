import type { ApiTransport, ContactDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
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

function store(server: { contacts: ContactDto[]; fail?: boolean; lists?: number }) {
	const transport: ApiTransport = {
		request: (path, init) => {
			const method = init?.method ?? 'GET';
			if (server.fail && method !== 'GET')
				return Promise.resolve(
					new Response(JSON.stringify({ error: 'invalid', message: 'nope' }), { status: 422 })
				);
			if (method === 'GET') {
				server.lists = (server.lists ?? 0) + 1;
				return Promise.resolve(new Response(JSON.stringify({ contacts: server.contacts })));
			}
			if (method === 'DELETE') return Promise.resolve(new Response(null, { status: 204 }));
			const body = JSON.parse(init?.body as string) as Partial<ContactDto>;
			const id = Number(/\d+$/.exec(path)?.[0] ?? 99);
			const base = server.contacts.find((c) => c.id === id) ?? contact(id, '');
			const saved = { ...base, ...body, name: body.displayName ?? base.name };
			return Promise.resolve(new Response(JSON.stringify(saved), { status: 201 }));
		},
		events: () => () => {}
	};
	return new ContactsStore(new Api(transport));
}

describe('ContactsStore', () => {
	it('loads once and finds a contact by any of its addresses', async () => {
		const server = {
			contacts: [
				contact(1, 'Ana', { emails: [{ value: 'Ana@Sousa.family' }, { value: 'a@b.ch' }] })
			],
			lists: 0
		};
		const contacts = store(server);
		expect(contacts.byEmail('ana@sousa.family')).toBeUndefined();
		await contacts.ensure();
		await contacts.ensure();
		expect(server.lists).toBe(1);
		expect(contacts.byEmail('ANA@sousa.FAMILY')?.id).toBe(1);
		expect(contacts.byEmail('a@b.ch')?.id).toBe(1);
		expect(contacts.byEmail(null)).toBeUndefined();
	});

	it('keeps the list sorted as contacts are added', async () => {
		const contacts = store({ contacts: [contact(1, 'Ben')] });
		await contacts.ensure();
		await contacts.create({ displayName: 'Ana' });
		expect(contacts.contacts.map((c) => c.name)).toEqual(['Ana', 'Ben']);
	});

	it('restores a contact when the server refuses a change or a delete', async () => {
		const server = { contacts: [contact(1, 'Ben', { favorite: false })], fail: true };
		const contacts = store(server);
		await contacts.ensure();
		const saving = contacts.update(1, { favorite: true });
		expect(contacts.get(1)?.favorite).toBe(true);
		await expect(saving).rejects.toMatchObject({ status: 422 });
		expect(contacts.get(1)?.favorite).toBe(false);
		server.fail = false;
		await contacts.remove(1);
		expect(contacts.contacts).toEqual([]);
	});

	it('keeps a contact deleted while a change to it is still answered', async () => {
		const contacts = store({ contacts: [contact(1, 'Ben')] });
		await contacts.ensure();
		const saving = contacts.update(1, { favorite: true });
		await contacts.remove(1);
		await saving;
		expect(contacts.contacts).toEqual([]);
	});

	it('names an address after its contact', async () => {
		const contacts = store({
			contacts: [contact(1, 'Ben B.', { emails: [{ value: 'ben@x.ch' }] })]
		});
		await contacts.ensure();
		expect(contacts.named({ name: 'ben', email: 'BEN@x.ch' })).toEqual({
			name: 'Ben B.',
			email: 'BEN@x.ch'
		});
		expect(contacts.named({ name: null, email: 'cy@x.ch' })).toEqual({
			name: null,
			email: 'cy@x.ch'
		});
		expect(contacts.named(null)).toBeNull();
	});

	it('applies contact changes from the feed', async () => {
		const contacts = store({ contacts: [contact(1, 'Ben'), contact(2, 'Cy')] });
		await contacts.ensure();
		contacts.changes({
			next: 'x',
			more: false,
			changes: [
				{ seq: 1, entity: 'contact', id: 2, op: { kind: 'delete' }, payload: null },
				{ seq: 2, entity: 'contact', id: 3, op: { kind: 'upsert' }, payload: contact(3, 'Al') },
				{ seq: 3, entity: 'thread', id: 1, op: { kind: 'upsert' }, payload: null }
			]
		});
		expect(contacts.contacts.map((c) => c.id)).toEqual([3, 1]);
	});
});
