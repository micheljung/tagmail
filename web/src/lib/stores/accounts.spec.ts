import type { AccountStatusDto, ApiTransport } from '@tagmail/api-types';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Api } from '../transport/api';
import { AccountsStore, STATUS_POLL_MS, type PollDocument } from './accounts.svelte';

function status(id: number, change: Partial<AccountStatusDto> = {}): AccountStatusDto {
	return {
		id,
		name: `Account ${id}`,
		email: null,
		status: 'active',
		phase: 'live',
		mailboxesTotal: 1,
		mailboxesLive: 1,
		textPending: 0,
		lastError: null,
		problem: null,
		problemReason: null,
		capabilities: [],
		degraded: [],
		...change
	};
}

function store(server: { status: AccountStatusDto[] }) {
	const calls: string[] = [];
	const transport: ApiTransport = {
		request: (path) => {
			calls.push(path);
			const body = path === '/api/status' ? { accounts: server.status } : { accounts: [] };
			return Promise.resolve(new Response(JSON.stringify(body)));
		},
		events: () => () => {}
	};
	return { accounts: new AccountsStore(new Api(transport)), calls };
}

function fakeDocument() {
	const doc = Object.assign(new EventTarget(), { hidden: false });
	return {
		doc: doc as unknown as PollDocument,
		hide: (hidden: boolean) => {
			doc.hidden = hidden;
			doc.dispatchEvent(new Event('visibilitychange'));
		}
	};
}

const statusCalls = (calls: string[]) => calls.filter((p) => p === '/api/status').length;

describe('AccountsStore', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('joins a running load, or fetches again after it when asked for fresh data', async () => {
		const server = { status: [status(1)] };
		const { accounts, calls } = store(server);
		const first = accounts.load();
		void accounts.load();
		server.status = [status(1), status(2)];
		const fresh = accounts.load(true);
		await Promise.all([first, fresh]);
		expect(statusCalls(calls)).toBe(2);
		expect(accounts.status.map((s) => s.id)).toEqual([1, 2]);
	});

	it('lists the accounts whose sign-in failed, and every problem', async () => {
		const server = {
			status: [
				status(1),
				status(2, { problem: 'auth_failed', problemReason: 'bad password' }),
				status(3, { lastError: 'connection refused' }),
				status(4, { problem: 'sync_failing', problemReason: 'timed out', lastError: 'timed out' })
			]
		};
		const { accounts } = store(server);
		expect(accounts.authFailed).toEqual([]);
		await accounts.load();
		expect(accounts.authFailed).toEqual([2]);
		expect(accounts.problems).toEqual([
			{ id: 2, problem: 'auth_failed' },
			{ id: 4, problem: 'sync_failing' }
		]);

		server.status = [status(1), status(2), status(3)];
		await accounts.load();
		expect(accounts.authFailed).toEqual([]);
	});

	it('polls the status while the page is visible and stops when hidden or stopped', async () => {
		const server = { status: [status(1)] };
		const { accounts, calls } = store(server);
		const { doc, hide } = fakeDocument();
		const stop = accounts.poll(doc);

		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS);
		expect(statusCalls(calls)).toBe(1);
		server.status = [status(1, { problem: 'auth_failed' })];
		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS);
		expect(statusCalls(calls)).toBe(2);
		expect(accounts.authFailed).toEqual([1]);
		expect(calls).not.toContain('/api/accounts');

		hide(true);
		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS * 3);
		expect(statusCalls(calls)).toBe(2);

		server.status = [status(1)];
		hide(false);
		await vi.advanceTimersByTimeAsync(0);
		expect(statusCalls(calls)).toBe(3);
		expect(accounts.authFailed).toEqual([]);
		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS);
		expect(statusCalls(calls)).toBe(4);

		stop();
		hide(true);
		hide(false);
		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS * 3);
		expect(statusCalls(calls)).toBe(4);
	});

	it('keeps the last status when a poll fails', async () => {
		const server = { status: [status(1, { problem: 'auth_failed' })] };
		let down = false;
		const transport: ApiTransport = {
			request: (path) =>
				down
					? Promise.reject(new TypeError('offline'))
					: Promise.resolve(
							new Response(
								JSON.stringify(
									path === '/api/status' ? { accounts: server.status } : { accounts: [] }
								)
							)
						),
			events: () => () => {}
		};
		const accounts = new AccountsStore(new Api(transport));
		await accounts.load();
		const { doc } = fakeDocument();
		const stop = accounts.poll(doc);
		down = true;
		await vi.advanceTimersByTimeAsync(STATUS_POLL_MS);
		expect(accounts.authFailed).toEqual([1]);
		stop();
	});

	it('reorders at once and groups items by the account order', async () => {
		const sent: unknown[] = [];
		let order = [1, 2];
		const transport: ApiTransport = {
			request: (path, init) => {
				if (path === '/api/accounts/order') {
					const { ids } = JSON.parse(init!.body as string) as { ids: number[] };
					sent.push(ids);
					order = ids;
				}
				const accounts = order.map((id) => ({ id, name: `Account ${id}` }));
				const body = path === '/api/status' ? { accounts: [] } : { accounts };
				return Promise.resolve(new Response(JSON.stringify(body)));
			},
			events: () => () => {}
		};
		const accounts = new AccountsStore(new Api(transport));
		await accounts.load();

		const saved = accounts.reorder([2, 1]);
		expect(accounts.accounts.map((a) => a.id)).toEqual([2, 1]);
		await saved;
		expect(sent).toEqual([[2, 1]]);
		expect(accounts.accounts.map((a) => a.id)).toEqual([2, 1]);

		const items = [{ accountId: 1 }, { accountId: 2 }];
		expect(accounts.inOrder(items)).toEqual([{ accountId: 2 }, { accountId: 1 }]);
	});
});
