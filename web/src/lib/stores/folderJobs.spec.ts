import type { ApiTransport, ChangesDto, FolderJobDto, MailboxDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import { Api } from '../transport/api';
import { EventHub } from './events.svelte';
import {
	FolderJobs,
	changedCount,
	changedText,
	deleteFolderText,
	folderJobText,
	labelPath,
	mergeTarget
} from './folderJobs.svelte';

function job(over: Partial<FolderJobDto> = {}): FolderJobDto {
	return {
		id: 1,
		accountId: 1,
		kind: 'delete',
		mailboxName: 'INBOX.Templates',
		path: 'Templates',
		labelName: null,
		phase: 'pending',
		done: 0,
		total: 0,
		error: null,
		...over
	};
}

function box(over: Partial<MailboxDto> = {}): MailboxDto {
	return {
		id: 23,
		accountId: 1,
		name: 'INBOX.Templates',
		delimiter: '.',
		specialUse: null,
		path: 'Templates',
		hidden: true,
		role: null,
		messages: 2,
		unread: 0,
		...over
	};
}

describe('folder job texts', () => {
	it('names Horde and Thunderbird in the delete confirmation', () => {
		expect(deleteFolderText('Templates', 2)).toBe(
			'Templates contains 2 messages. Horde and Thunderbird use this folder for message templates; deleting it removes them for both.'
		);
		expect(deleteFolderText('Vorlagen', 1)).toMatch(/^Vorlagen contains 1 message\. /);
		expect(changedText(5)).toBe(
			'This folder changed and now has 5 messages. Review and confirm again.'
		);
	});

	it('reads the live count of a runner `changed` error', () => {
		expect(changedCount('changed: the server has 4 messages')).toBe(4);
		expect(changedCount('imap: NO')).toBeNull();
		expect(changedCount(null)).toBeNull();
	});

	it('describes each phase and outcome', () => {
		expect(folderJobText(job())).toBe('Deleting on the server · Starting…');
		expect(folderJobText(job({ kind: 'convert', phase: 'transfer', done: 1, total: 3 }))).toBe(
			'Converting on the server · 1 of 3 messages'
		);
		expect(folderJobText(job({ phase: 'done' }))).toBe('Deleted folder Templates');
		expect(
			folderJobText(job({ kind: 'convert', phase: 'done', path: 'Projects/Foo', labelName: 'Foo' }))
		).toBe('Converted Projects/Foo to the label Foo');
		expect(
			folderJobText(job({ phase: 'failed', error: 'changed: the server has 4 messages' }))
		).toBe('Nothing was deleted: the folder changed on the server (4 messages). Try again.');
		expect(folderJobText(job({ phase: 'failed', error: 'imap: NO' }))).toBe(
			"Couldn't delete Templates: imap: NO"
		);
	});
});

describe('labelPath', () => {
	it('trims segments and refuses empty ones, as the server', () => {
		expect(labelPath(' Projects / Foo ')).toEqual({ name: 'Projects/Foo' });
		for (const bad of ['', '  ', 'a//b', '/a', 'a/', 'a/ /b']) {
			expect(labelPath(bad)).toHaveProperty('error');
		}
		expect(labelPath('x'.repeat(201))).toHaveProperty('error');
	});

	it('finds the label a convert merges into, case-insensitively', () => {
		const labels = [{ key: 'work', name: 'Work', color: null, accountIds: [1] }];
		expect(mergeTarget(' work ', labels)?.name).toBe('Work');
		expect(mergeTarget('Work/2026', labels)).toBeUndefined();
		expect(mergeTarget('a//b', labels)).toBeUndefined();
	});
});

describe('FolderJobs', () => {
	function setup(list: FolderJobDto[], mailboxes: MailboxDto[]) {
		let emit: ((page: ChangesDto) => void) | null = null;
		const transport: ApiTransport = {
			request: (path) => {
				expect(path).toBe('/api/folder-jobs');
				return Promise.resolve(new Response(JSON.stringify(list)));
			},
			events: (_since, on) => {
				emit = (page) => on({ type: 'changes', id: page.next, data: page });
				return () => {};
			}
		};
		const nav = {
			mailboxes,
			loads: 0,
			load: () => {
				nav.loads++;
				return Promise.resolve();
			}
		};
		const errors: string[] = [];
		const jobs = new FolderJobs(new Api(transport), nav, (t) => errors.push(t));
		const hub = new EventHub(transport);
		hub.start(undefined);
		const send = (j: FolderJobDto) =>
			emit!({
				changes: [{ seq: 1, entity: 'folder_job', id: j.id, op: { kind: 'upsert' }, payload: j }],
				next: 'c',
				more: false
			});
		return { jobs, hub, nav, send, errors };
	}

	it('loads the list and follows events to the end, telling listeners once', async () => {
		const templates = box();
		const { jobs, hub, nav, send } = setup([job({ id: 7 })], [templates]);
		const finished: [FolderJobDto, number | null][] = [];
		jobs.onFinish((j, id) => finished.push([j, id]));
		jobs.follow(hub);
		await jobs.load();
		expect(jobs.busy(templates)).toBe(true);
		expect(jobs.jobFor(templates)?.id).toBe(7);

		// The mailbox leaves the nav before the job is recorded as done.
		nav.mailboxes.length = 0;
		send(job({ id: 7, phase: 'delete' }));
		expect(finished).toEqual([]);
		send(job({ id: 7, phase: 'done' }));
		send(job({ id: 7, phase: 'done' }));
		expect(finished).toEqual([[job({ id: 7, phase: 'done' }), 23]]);
		expect(nav.loads).toBe(1);
		expect(jobs.jobFor(templates)).toBeUndefined();
	});

	it('keeps a failed job as the folder status and a finished event over a stale list', async () => {
		const templates = box();
		const failed = job({ id: 3, phase: 'failed', error: 'changed: the server has 4 messages' });
		const { jobs } = setup([job({ id: 3 })], [templates]);
		// The list (still pending) arrives after the event that ended the job.
		jobs.queued(3, 23);
		jobs.track(failed);
		await jobs.load();
		expect(jobs.jobFor(templates)).toEqual(failed);
		expect(jobs.busy(templates)).toBe(false);
	});
});
