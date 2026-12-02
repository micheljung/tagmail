import type {
	AddressBookDto,
	ApiTransport,
	ChangesDto,
	ContactDto,
	OpDto
} from '@tagmail/api-types';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Api } from '../transport/api';
import { ContactsStore, NotSavedYet } from './contacts.svelte';

const BOOK = '/dav/contacts/';

function contact(id: number, name: string, extra: Partial<ContactDto> = {}): ContactDto {
	return {
		id,
		accountId: 1,
		addressbookHref: BOOK,
		uid: `u${Math.abs(id)}`,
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
		syncState: 'synced',
		opId: null,
		...extra
	};
}

function book(href: string, extra: Partial<AddressBookDto> = {}): AddressBookDto {
	return {
		id: 1,
		accountId: 1,
		href,
		displayName: href,
		visible: true,
		sort: null,
		writable: true,
		isDefault: false,
		...extra
	};
}

function op(opId: string, kind: OpDto['kind'] = 'contact.create'): OpDto {
	return {
		opId,
		seq: 1,
		accountId: 1,
		kind,
		status: 'pending',
		error: null,
		attempts: 0,
		threadIds: [],
		label: null,
		mailboxId: null,
		createdAt: 0,
		domain: 'contact',
		calendar: null,
		contact: { addressbookHref: BOOK, uid: 'u', name: null, conflict: false }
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
	const ops: OpDto[] = [];
	let n = 0;
	const store = new ContactsStore(new Api(transport), {
		onOp: (o) => ops.push(o),
		uuid: () => `op-${++n}`,
		savedWaitMs: 5000
	});
	const last = () => calls[calls.length - 1];
	return { store, calls, last, ops };
}

type Harness = ReturnType<typeof harness>;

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

/** Answers the two requests of a load. */
function answerLoad(h: Harness, list: ContactDto[], books = [book(BOOK, { isDefault: true })]) {
	const pending = h.calls.slice(-2);
	pending
		.find((c) => c.path.startsWith('/api/contacts'))!
		.answer(200, {
			contacts: list,
			configured: books.length > 0
		});
	pending.find((c) => c.path === '/api/addressbooks')!.answer(200, { addressbooks: books });
}

async function loaded(list: ContactDto[], books?: AddressBookDto[]) {
	const h = harness();
	const loading = h.store.ensure();
	answerLoad(h, list, books);
	await loading;
	return h;
}

describe('ContactsStore', () => {
	it('loads once and finds a contact by any of its addresses', async () => {
		const h = harness();
		const ana = contact(1, 'Ana', { emails: [{ value: 'Ana@Sousa.family' }, { value: 'a@b.ch' }] });
		expect(h.store.byEmail('ana@sousa.family')).toBeUndefined();
		const again = h.store.ensure();
		expect(h.calls).toHaveLength(2);
		answerLoad(h, [ana]);
		await again;
		await h.store.ensure();
		expect(h.calls).toHaveLength(2);
		expect(h.store.configured).toBe(true);
		expect(h.store.byEmail('ANA@sousa.FAMILY')?.id).toBe(1);
		expect(h.store.named({ name: 'x', email: 'a@b.ch' })).toEqual({ name: 'Ana', email: 'a@b.ch' });
		expect(h.store.named(null)).toBeNull();
	});

	it('knows when no address book is connected', async () => {
		const h = await loaded([], []);
		expect(h.store.configured).toBe(false);
		expect(h.store.defaultBook).toBeNull();
		// A book found later (the feed) connects it.
		h.store.changes(
			page({
				seq: 1,
				entity: 'address_book',
				id: 4,
				op: { kind: 'upsert' },
				payload: book(BOOK, { id: 4 })
			})
		);
		expect(h.store.configured).toBe(true);
		expect(h.store.defaultBook?.href).toBe(BOOK);
	});

	it('hides the contacts of hidden books and counts every book', async () => {
		const work = book('/dav/work/', { id: 2, visible: false });
		const h = await loaded(
			[contact(1, 'Ana'), contact(2, 'Ben', { addressbookHref: work.href })],
			[book(BOOK, { isDefault: true }), work]
		);
		expect(h.store.shown.map((c) => c.name)).toEqual(['Ana']);
		expect(h.store.count(work)).toBe(1);
		// Mail still knows the hidden book's people.
		expect(h.store.get(2)?.name).toBe('Ben');

		const showing = h.store.patchBook({ accountId: 1, href: work.href, visible: true });
		expect(h.store.shown.map((c) => c.name)).toEqual(['Ana', 'Ben']);
		expect(h.last()).toMatchObject({
			method: 'PATCH',
			path: '/api/addressbooks',
			body: { accountId: 1, href: work.href, visible: true }
		});
		h.last().answer(503, { error: 'offline', message: 'offline' });
		await expect(showing).rejects.toMatchObject({ status: 503 });
		expect(h.store.shown.map((c) => c.name)).toEqual(['Ana']);
	});

	it('makes one default book per account', async () => {
		const work = book('/dav/work/', { id: 2 });
		const h = await loaded([], [book(BOOK, { isDefault: true }), work]);
		const saving = h.store.patchBook({ accountId: 1, href: work.href, default: true });
		expect(h.store.defaultBook?.href).toBe(work.href);
		expect(h.store.books.filter((b) => b.isDefault)).toHaveLength(1);
		h.last().answer(200, { ...work, isDefault: true });
		await saving;
		expect(h.store.defaultBook?.href).toBe(work.href);
	});

	it('replays feed pages that arrive while the list loads', async () => {
		const h = harness();
		const loading = h.store.load();
		h.store.changes(page(upsert(contact(2, 'Cy')), gone(1, 2)));
		answerLoad(h, [contact(1, 'Ben')]);
		await loading;
		expect(h.store.contacts.map((c) => c.name)).toEqual(['Cy']);
	});

	it('drops a load answered after logout', async () => {
		const h = harness();
		const loading = h.store.load();
		h.store.clear();
		answerLoad(h, [contact(1, 'Ben')]);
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

	it('creates with an op id and the chosen book, showing the pending contact', async () => {
		const h = await loaded([contact(1, 'Ben')]);
		const creating = h.store.create({ displayName: 'Ana' }, { accountId: 1, href: '/dav/work/' });
		expect(h.last()).toMatchObject({
			method: 'POST',
			path: '/api/contacts',
			body: { displayName: 'Ana', opId: 'op-1', accountId: 1, addressbookHref: '/dav/work/' }
		});
		const pending = contact(-7, 'Ana', { syncState: 'pending', opId: 'op-1' });
		h.last().answer(202, { op: op('op-1'), contact: pending });
		expect((await creating).id).toBe(-7);
		expect(h.store.contacts.map((c) => c.name)).toEqual(['Ana', 'Ben']);
		expect(h.ops.map((o) => o.opId)).toEqual(['op-1']);
	});

	it('re-sends a create the network lost with the same op id', async () => {
		vi.useFakeTimers();
		try {
			const transportCalls: unknown[] = [];
			const store = new ContactsStore(
				new Api({
					request: (_path, init) => {
						transportCalls.push(JSON.parse(init!.body as string));
						if (transportCalls.length === 1) return Promise.reject(new TypeError('offline'));
						return Promise.resolve(
							new Response(JSON.stringify({ op: op('same'), contact: contact(-1, 'Ana') }), {
								status: 200
							})
						);
					},
					events: () => () => {}
				}),
				{ uuid: () => 'same', resendDelayMs: 10 }
			);
			const creating = store.create({ displayName: 'Ana' });
			await vi.advanceTimersByTimeAsync(10);
			await creating;
			expect(transportCalls).toEqual([
				{ displayName: 'Ana', opId: 'same' },
				{ displayName: 'Ana', opId: 'same' }
			]);
		} finally {
			vi.useRealTimers();
		}
	});

	it('swaps a new contact for the copy it landed as, in either feed order', async () => {
		const h = await loaded([]);
		const creating = h.store.create({ displayName: 'Ana' });
		const pending = contact(-3, 'Ana', { uid: 'ana', syncState: 'pending', opId: 'op-1' });
		h.last().answer(202, { op: op('op-1'), contact: pending });
		await creating;
		expect(h.store.realId(-3)).toBe(-3);

		const landed = contact(9, 'Ana', { uid: 'ana' });
		h.store.changes(page(upsert(landed)));
		expect(h.store.contacts.map((c) => c.id)).toEqual([9]);
		expect(h.store.realId(-3)).toBe(9);
		h.store.changes(page(gone(-3)));
		expect(h.store.contacts.map((c) => c.id)).toEqual([9]);
	});

	it('a reload finds where a new contact landed', async () => {
		const h = await loaded([contact(-3, 'Ana', { uid: 'ana', syncState: 'pending' })]);
		const reload = h.store.load();
		answerLoad(h, [contact(9, 'Ana', { uid: 'ana' })]);
		await reload;
		expect(h.store.realId(-3)).toBe(9);
	});

	it('edits a contact that is still being saved once it has its id', async () => {
		const pending = contact(-3, 'Ana', { uid: 'ana', syncState: 'pending', opId: 'op-0' });
		const h = await loaded([pending]);
		const saving = h.store.update(-3, { title: 'CEO' });
		await flush();
		expect(h.calls).toHaveLength(2);
		h.store.changes(page(upsert(contact(9, 'Ana', { uid: 'ana' })), gone(-3)));
		await flush();
		expect(h.last()).toMatchObject({
			method: 'PATCH',
			path: '/api/contacts/9',
			body: { title: 'CEO', opId: 'op-1' }
		});
		const edited = contact(9, 'Ana', { uid: 'ana', title: 'CEO', syncState: 'pending' });
		h.last().answer(202, { op: op('op-1', 'contact.update'), contact: edited });
		expect(await saving).toMatchObject({ id: 9, title: 'CEO' });
		expect(h.store.get(9)?.syncState).toBe('pending');
	});

	it('gives up on a contact that does not reach the server', async () => {
		vi.useFakeTimers();
		try {
			const h = await loaded([contact(-3, 'Ana', { syncState: 'pending' })]);
			const saving = h.store.update(-3, { title: 'CEO' });
			const failed = expect(saving).rejects.toBeInstanceOf(NotSavedYet);
			await vi.advanceTimersByTimeAsync(5000);
			await failed;
			expect(h.calls).toHaveLength(2);
		} finally {
			vi.useRealTimers();
		}
	});

	it("shows the server's answer to an edit; older feed echoes do not undo it", async () => {
		const ben = contact(1, 'Ben', { org: 'Acme' });
		const h = await loaded([ben]);
		const saving = h.store.update(1, { title: 'CEO' });
		// The server answers before showing anything.
		expect(h.store.get(1)?.title).toBeNull();
		h.store.changes(page(upsert({ ...ben, favorite: true })));
		expect(h.store.get(1)?.favorite).toBe(false);
		h.last().answer(202, {
			op: op('op-1', 'contact.update'),
			contact: { ...ben, title: 'CEO', syncState: 'pending', opId: 'op-1' }
		});
		await saving;
		expect(h.store.get(1)).toMatchObject({ title: 'CEO', syncState: 'pending' });
		h.store.changes(page(upsert({ ...ben, title: 'CEO' })));
		expect(h.store.get(1)?.syncState).toBe('synced');
	});

	it('a write that lands before its answer arrives does not stay pending', async () => {
		const ben = contact(1, 'Ben');
		const h = await loaded([ben]);
		const saving = h.store.update(1, { title: 'CEO' });
		const pending = { ...ben, title: 'CEO', syncState: 'pending' as const, opId: 'op-1' };
		const opDone = {
			seq: 3,
			entity: 'contact_op' as const,
			id: 1,
			op: { kind: 'upsert' as const },
			payload: { ...op('op-1', 'contact.update'), status: 'done' }
		};
		// A fast server: queued, written and synced before the 202 is read.
		h.store.changes(page(upsert(pending), opDone, upsert({ ...ben, title: 'CEO' }, 4)));
		h.last().answer(202, { op: op('op-1', 'contact.update'), contact: pending });
		await saving;
		expect(h.store.get(1)).toMatchObject({ title: 'CEO', syncState: 'synced' });
	});

	it('a feed copy from before the write does not replace its answer', async () => {
		const ben = contact(1, 'Ben');
		const h = await loaded([ben]);
		const saving = h.store.update(1, { title: 'CEO' });
		h.store.changes(page(upsert({ ...ben, favorite: true })));
		const pending = { ...ben, title: 'CEO', syncState: 'pending' as const, opId: 'op-1' };
		h.last().answer(202, { op: op('op-1', 'contact.update'), contact: pending });
		await saving;
		expect(h.store.get(1)).toMatchObject({ title: 'CEO', syncState: 'pending' });
	});

	it('a feed copy that came during a refused write still applies', async () => {
		const ben = contact(1, 'Ben');
		const h = await loaded([ben]);
		const saving = h.store.update(1, { org: 'x' });
		h.store.changes(page(upsert({ ...ben, favorite: true })));
		h.last().answer(422, { error: 'invalid', message: 'nope' });
		await expect(saving).rejects.toMatchObject({ status: 422 });
		expect(h.store.get(1)?.favorite).toBe(true);
	});

	it('a new contact the feed dropped before its answer is not added back', async () => {
		const h = await loaded([]);
		const creating = h.store.create({ displayName: 'Ana' });
		const pending = contact(-4, 'Ana', { syncState: 'pending', opId: 'op-1' });
		h.store.changes(page(upsert(pending), gone(-4, 2)));
		h.last().answer(202, { op: op('op-1'), contact: pending });
		await creating;
		expect(h.store.contacts).toEqual([]);
	});

	it('leaves the contact as it was when the server refuses an edit', async () => {
		const h = await loaded([contact(1, 'Ben', { org: 'Acme' })]);
		const saving = h.store.update(1, { org: 'Other' });
		h.last().answer(422, { error: 'invalid', message: 'nope' });
		await expect(saving).rejects.toMatchObject({ status: 422 });
		expect(h.store.get(1)).toMatchObject({ org: 'Acme' });
		expect(h.ops).toEqual([]);
	});

	it('keeps a contact deleted while a change to it is still answered', async () => {
		const h = await loaded([contact(1, 'Ben')]);
		const saving = h.store.update(1, { favorite: true });
		h.store.changes(page(gone(1)));
		h.last().answer(202, { op: op('op-1'), contact: contact(1, 'Ben', { favorite: true }) });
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

		it('deletes only once the undo time is over, with an op id', async () => {
			const h = await loaded([contact(1, 'Ben')]);
			h.store.removeLater(1, 6000, () => {});
			expect(h.store.contacts).toEqual([]);
			expect(h.calls).toHaveLength(2);
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.last()).toMatchObject({ method: 'DELETE', path: '/api/contacts/1?opId=op-1' });
			h.last().answer(202, { op: op('op-1', 'contact.delete'), contact: null });
			await vi.advanceTimersByTimeAsync(0);
			expect(h.ops.map((o) => o.kind)).toEqual(['contact.delete']);
		});

		it('undo brings the same contact back without a request', async () => {
			const h = await loaded([contact(1, 'Ben')]);
			const undo = h.store.removeLater(1, 6000, () => {});
			undo();
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls).toHaveLength(2);
			expect(h.store.get(1)?.uid).toBe('u1');
		});

		it('takes a 404 as done and restores on other failures', async () => {
			const h = await loaded([contact(1, 'Ben'), contact(2, 'Cy')]);
			const failed = vi.fn();
			h.store.removeLater(1, 10, failed);
			h.store.removeLater(2, 10, failed);
			await vi.advanceTimersByTimeAsync(10);
			const [one, two] = h.calls.slice(2);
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
			answerLoad(h, [contact(1, 'Ben'), contact(2, 'Cy')]);
			await reload;
			expect(h.store.contacts).toEqual([]);
			h.store.changes(page(gone(1)));
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls.filter((c) => c.method === 'DELETE').map((c) => c.path)).toEqual([
				'/api/contacts/2?opId=op-1'
			]);
		});

		it('a new contact deleted before it lands stays hidden and is deleted by its id', async () => {
			const h = await loaded([contact(-3, 'Ana', { uid: 'ana', syncState: 'pending' })]);
			const undo = h.store.removeLater(-3, 6000, () => {});
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls).toHaveLength(2);
			h.store.changes(page(upsert(contact(9, 'Ana', { uid: 'ana' })), gone(-3)));
			expect(h.store.contacts).toEqual([]);
			await vi.advanceTimersByTimeAsync(0);
			expect(h.last()).toMatchObject({ method: 'DELETE', path: '/api/contacts/9?opId=op-1' });
			undo();
			expect(h.store.contacts).toEqual([]);
		});

		it('undo after a new contact landed brings back the landed copy', async () => {
			const h = await loaded([contact(-3, 'Ana', { uid: 'ana', syncState: 'pending' })]);
			const undo = h.store.removeLater(-3, 6000, () => {});
			h.store.changes(page(upsert(contact(9, 'Ana', { uid: 'ana' })), gone(-3)));
			undo();
			expect(h.store.contacts.map((c) => [c.id, c.syncState])).toEqual([[9, 'synced']]);
			await vi.advanceTimersByTimeAsync(6000);
			expect(h.calls).toHaveLength(2);
		});
	});
});
