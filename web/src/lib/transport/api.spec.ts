import type { ApiTransport } from '@tagmail/api-types';
import { describe, expect, it, vi } from 'vitest';
import { encodeIdIndex } from '../../../e2e/mock/idIndex';
import { Api, ApiError, CURSOR_HEADER, PARTIAL_HEADER, downloadUrl, renderUrl } from './api';

function api(handler: (path: string, init?: RequestInit) => Response) {
	const transport: ApiTransport = {
		request: (path, init) => Promise.resolve(handler(path, init)),
		events: () => () => {}
	};
	return new Api(transport);
}

describe('Api', () => {
	it('runs the logout hook first and logs out even when it fails', async () => {
		const seen: string[] = [];
		const client = api((path) => {
			seen.push(path);
			return new Response(null, { status: 204 });
		});
		client.beforeLogout = () => {
			seen.push('hook');
			return Promise.reject(new Error('no service worker'));
		};
		await client.logout();
		expect(seen).toEqual(['hook', '/api/auth/logout']);
	});

	it('decodes a view index with its cursor', async () => {
		const seen: string[] = [];
		const client = api((path) => {
			seen.push(path);
			return new Response(encodeIdIndex([9, 4, 7]), { headers: { [CURSOR_HEADER]: 'e:3' } });
		});
		const index = await client.viewIndex('search:after:2026/01/01 "a b"');
		expect(Array.from(index.ids)).toEqual([9, 4, 7]);
		expect(index.cursor).toBe('e:3');
		expect(index.partial).toBe(false);
		expect(seen[0]).toBe('/api/views/search%3Aafter%3A2026%2F01%2F01%20%22a%20b%22/index');
	});

	it('flags a search the desktop answered from local mail only', async () => {
		const client = api(
			() =>
				new Response(encodeIdIndex([2]), {
					headers: { [CURSOR_HEADER]: 'e:3', [PARTIAL_HEADER]: 'offline' }
				})
		);
		expect((await client.viewIndex('search:old')).partial).toBe(true);
	});

	it('asks for calendar events in a range of some calendars', async () => {
		const seen: string[] = [];
		const client = api((path) => {
			seen.push(path);
			return new Response(JSON.stringify({ events: [] }));
		});
		await client.calendarEvents(10, 20, []);
		await client.calendarEvents(10, 20, [{ accountId: 2, calendarHref: '/dav/a b/' }]);
		expect(seen).toEqual([
			'/api/calendar/events?from=10&to=20',
			'/api/calendar/events?from=10&to=20&calendars=2%3A%2Fdav%2Fa+b%2F'
		]);
	});

	it('opens one event by its href as a single path segment', async () => {
		const seen: string[] = [];
		const client = api((path) => {
			seen.push(path);
			return new Response(JSON.stringify({}));
		});
		await client.calendarEvent(2, '/dav/work/a b.ics');
		await client.calendarEvent(2, '/dav/work/a.ics', 'TZID=Europe/Zurich:20261201T090000');
		expect(seen).toEqual([
			'/api/calendar/events/2/%2Fdav%2Fwork%2Fa%20b.ics',
			'/api/calendar/events/2/%2Fdav%2Fwork%2Fa.ics?recurrenceId=TZID%3DEurope%2FZurich%3A20261201T090000'
		]);
	});

	it('reaches the contact routes with encoded queries and methods', async () => {
		const seen: [string, string | undefined, string | undefined][] = [];
		const client = api((path, init) => {
			seen.push([path, init?.method, init?.body as string | undefined]);
			if (path.startsWith('/api/contacts/suggest'))
				return new Response(JSON.stringify({ suggestions: [] }));
			if (path === '/api/contacts/export') return new Response('BEGIN:VCARD');
			if (path === '/api/addressbooks' && !init?.method)
				return new Response(JSON.stringify({ addressbooks: [] }));
			return new Response(JSON.stringify({ contacts: [], configured: false }));
		});
		expect(await client.contacts('a&b')).toEqual({ contacts: [], configured: false });
		await client.suggestContacts('an a', 8);
		await client.updateContact(3, { org: '' });
		await client.deleteContact(3, 'op 1');
		await client.importContacts('BEGIN:VCARD', { accountId: 2, addressbookHref: '/dav/a/' });
		expect(await client.addressBooks()).toEqual([]);
		await client.updateAddressBook({ accountId: 2, href: '/dav/a/', visible: false });
		await client.confirmCarddavHost(2, 'dav.example');
		expect(await (await client.exportContacts()).text()).toBe('BEGIN:VCARD');
		expect(seen).toEqual([
			['/api/contacts?q=a%26b', undefined, undefined],
			['/api/contacts/suggest?q=an+a&limit=8', undefined, undefined],
			['/api/contacts/3', 'PATCH', '{"org":""}'],
			['/api/contacts/3?opId=op+1', 'DELETE', undefined],
			[
				'/api/contacts/import',
				'POST',
				'{"vcf":"BEGIN:VCARD","accountId":2,"addressbookHref":"/dav/a/"}'
			],
			['/api/addressbooks', undefined, undefined],
			['/api/addressbooks', 'PATCH', '{"accountId":2,"href":"/dav/a/","visible":false}'],
			['/api/accounts/2/carddav/confirm-host', 'POST', '{"host":"dav.example"}'],
			['/api/contacts/export', undefined, undefined]
		]);
	});

	it('posts a view sync and treats 202 as done', async () => {
		const seen: [string, string | undefined][] = [];
		const client = api((path, init) => {
			seen.push([path, init?.method]);
			return path.includes('mailbox')
				? new Response(JSON.stringify({ error: 'not_found', message: 'no such mailbox' }), {
						status: 404
					})
				: new Response(null, { status: 202 });
		});
		await expect(client.syncView('account:2/label:a b')).resolves.toBeUndefined();
		expect(seen[0]).toEqual(['/api/views/account%3A2%2Flabel%3Aa%20b/sync', 'POST']);
		await expect(client.syncView('mailbox:9')).rejects.toMatchObject({
			status: 404,
			code: 'not_found'
		});
	});

	it('turns error bodies into ApiError and reports 401 outside auth routes', async () => {
		const onUnauthorized = vi.fn();
		const client = api(
			() =>
				new Response(JSON.stringify({ error: 'unauthorized', message: 'sign in' }), {
					status: 401
				})
		);
		client.onUnauthorized = onUnauthorized;
		await expect(client.threads([1, 2])).rejects.toMatchObject({
			status: 401,
			code: 'unauthorized',
			message: 'sign in'
		});
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
		await expect(client.login('nope')).rejects.toBeInstanceOf(ApiError);
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
	});

	it('posts folder deletes and converts and reads a changed count', async () => {
		const seen: [string, string | undefined, unknown][] = [];
		const client = api((path, init) => {
			const body = init?.body
				? (JSON.parse(init.body as string) as { expectedMessages?: number })
				: undefined;
			seen.push([path, init?.method, body]);
			if (path === '/api/folder-jobs') return new Response(JSON.stringify([]));
			return body?.expectedMessages === 3
				? new Response(JSON.stringify({ jobId: 7 }))
				: new Response(
						JSON.stringify({ error: 'changed', message: 'now 3 messages', messages: 3 }),
						{ status: 409 }
					);
		});
		expect(await client.deleteMailbox(4, { expectedMessages: 3 })).toEqual({ jobId: 7 });
		expect(await client.convertMailbox(4, { labelName: 'Work/Old', expectedMessages: 3 })).toEqual({
			jobId: 7
		});
		await expect(client.deleteMailbox(4, { expectedMessages: 2 })).rejects.toMatchObject({
			status: 409,
			code: 'changed',
			messages: 3
		});
		expect(await client.folderJobs()).toEqual([]);
		expect(seen).toEqual([
			['/api/mailboxes/4/delete', 'POST', { expectedMessages: 3 }],
			['/api/mailboxes/4/convert', 'POST', { labelName: 'Work/Old', expectedMessages: 3 }],
			['/api/mailboxes/4/delete', 'POST', { expectedMessages: 2 }],
			['/api/folder-jobs', undefined, undefined]
		]);
	});

	it('survives error responses without a JSON body', async () => {
		const client = api(
			() => new Response('bad gateway', { status: 502, statusText: 'Bad Gateway' })
		);
		await expect(client.mailboxes()).rejects.toMatchObject({ status: 502, code: 'http_502' });
	});

	it('builds render URLs', () => {
		expect(renderUrl(5, false)).toBe('/api/messages/5/render?images=0');
		expect(renderUrl(5, true)).toBe('/api/messages/5/render?images=1');
		expect(downloadUrl('/api/parts/abc?exp=1&sig=x')).toBe('/api/parts/abc?exp=1&sig=x&download=1');
		expect(downloadUrl('/api/parts/abc')).toBe('/api/parts/abc?download=1');
	});
});
