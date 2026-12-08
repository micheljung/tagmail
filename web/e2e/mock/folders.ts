import type { IncomingMessage, ServerResponse } from 'node:http';
import type {
	ArchiveModeDto,
	FolderJobDto,
	FolderJobKindDto,
	MailboxDto
} from '../../../packages/api-types/src/index.ts';
import {
	accountState,
	mailboxes,
	removeMailbox,
	setArchiveMode,
	setMailboxMessages,
	setMailboxUnread
} from './accounts.ts';
import { ensureLabel, type WriteContext } from './write.ts';

/**
 * Mock of the folder delete and convert-to-label jobs (`inboxns`), with the
 * guards and 409 bodies of the real server.
 */

const STEP_MS = 200;
/** As the server's `valid_label_path`. */
const MAX_LABEL_NAME = 200;
const MAX_KEYWORD = 200;
const LABEL_PREFIX = '$label_';
const SAFE = /^[A-Za-z0-9_.-]$/;

/** How the next job's runner ends; set with `POST /__mock/folder-jobs`. */
type RunMode = 'ok' | 'changed' | 'fail';

interface Request {
	id: number;
	kind: FolderJobKindDto;
	body: unknown;
}

const jobs = new Map<number, FolderJobDto>();
const requests: Request[] = [];
let nextJob = 1;
let runMode: RunMode = 'ok';
/** The live count a `changed` runner reports. */
let liveMessages = 0;
/** Jobs stay `pending` until `POST /__mock/folder-jobs/release`. */
let hold = false;
const held: (() => void)[] = [];
/** Bumped by a reset, so a previous test's job timers stop. */
let generation = 0;

export function resetFolders(): void {
	generation++;
	jobs.clear();
	requests.length = 0;
	runMode = 'ok';
	liveMessages = 0;
	hold = false;
	held.length = 0;
}

function active(job: FolderJobDto): boolean {
	return !['done', 'kept', 'failed'].includes(job.phase);
}

function isInbox(m: MailboxDto): boolean {
	return m.role === 'inbox' || m.name.toUpperCase() === 'INBOX';
}

/** The server's refusal of `kind` on `m`, else `null`. */
function refusal(m: MailboxDto, kind: FolderJobKindDto): string | null {
	if (isInbox(m)) return 'INBOX cannot be deleted or converted';
	if (m.role !== null) {
		return `${m.path} is the account's ${m.role} folder; it cannot be deleted or converted`;
	}
	if (kind === 'delete' && !m.hidden) {
		return 'only housekeeping folders such as Templates can be deleted';
	}
	const prefix = `${m.name}${m.delimiter ?? ''}`;
	if (
		m.delimiter &&
		mailboxes().some((o) => o.accountId === m.accountId && o.name.startsWith(prefix))
	) {
		return `${m.path} has sub-folders; move or delete them first`;
	}
	const account = accountState().accounts.find((a) => a.id === m.accountId);
	if (kind === 'convert' && account?.archiveMode === 'move_all') {
		return 'the account archives into All Mail (Gmail mode); its folders cannot be converted to labels';
	}
	return null;
}

function labelPathError(name: unknown): string | null {
	if (typeof name !== 'string' || !name.trim()) return 'a label needs a name';
	if (name.split('/').some((s) => !s.trim())) {
		return `label name ${JSON.stringify(name)} has an empty path segment`;
	}
	if ([...name].length > MAX_LABEL_NAME) return 'the label name is too long';
	// `$label_` plus each byte outside [A-Za-z0-9_.-] as `=XX`, as `encode_label`.
	const bytes = [...Buffer.from(name.trim())];
	const len =
		LABEL_PREFIX.length +
		bytes.reduce((n, b) => n + (SAFE.test(String.fromCharCode(b)) ? 1 : 3), 0);
	return len > MAX_KEYWORD
		? `the label keyword is ${len} bytes, over the limit of ${MAX_KEYWORD}`
		: null;
}

function publish(ctx: WriteContext, job: FolderJobDto): void {
	ctx.push([{ entity: 'folder_job', id: job.id, op: { kind: 'upsert' }, payload: { ...job } }]);
}

/** Walks `job` through its phases like the engine's runner, one event per step. */
function run(ctx: WriteContext, job: FolderJobDto, box: MailboxDto): void {
	const mode = runMode;
	runMode = 'ok';
	const gen = generation;
	const step = (next: () => void) =>
		setTimeout(() => {
			if (gen === generation) next();
		}, STEP_MS);
	const finish = () => {
		job.phase = 'done';
		job.done = job.total;
		if (job.kind === 'convert' && job.labelName) ensureLabel(ctx, job.labelName, job.accountId);
		removeMailbox(box.id);
		// sync::list drops the mailbox before the job is recorded as done.
		ctx.push([{ entity: 'mailbox', id: box.id, op: { kind: 'delete' }, payload: null }]);
		publish(ctx, job);
	};
	const transfer = () => {
		job.phase = 'transfer';
		if (job.done < job.total) job.done++;
		publish(ctx, job);
		if (job.done < job.total) return step(transfer);
		step(() => {
			job.phase = 'verify';
			publish(ctx, job);
			step(() => {
				job.phase = 'delete';
				publish(ctx, job);
				step(finish);
			});
		});
	};
	const start = () => {
		if (mode === 'changed') {
			job.phase = 'failed';
			job.error = `changed: the server has ${liveMessages} messages`;
			// The runner's sync brings the cached count up to date.
			setMailboxMessages(box.id, liveMessages);
			const now = mailboxes().find((m) => m.id === box.id);
			ctx.push([{ entity: 'mailbox', id: box.id, op: { kind: 'upsert' }, payload: now }]);
			return publish(ctx, job);
		}
		if (mode === 'fail') {
			job.phase = 'failed';
			job.error = 'imap: NO [CANNOT] Mailbox is in use';
			return publish(ctx, job);
		}
		if (job.kind === 'convert') return step(transfer);
		step(() => {
			job.phase = 'delete';
			publish(ctx, job);
			step(finish);
		});
	};
	publish(ctx, job);
	if (hold) held.push(start);
	else step(start);
}

/** Handles a folder job route; returns false when `path` is not one. */
export async function folderApi(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	const method = req.method ?? 'GET';
	if (url.pathname === '/api/folder-jobs' && method === 'GET') {
		ctx.send(res, 200, [...jobs.values()]);
		return true;
	}
	const m = /^\/api\/mailboxes\/(\d+)\/(delete|convert)$/.exec(url.pathname);
	if (!m || method !== 'POST') return false;
	const kind = m[2] as FolderJobKindDto;
	const text = (await ctx.readBody(req)).toString('utf8');
	const body = (text ? JSON.parse(text) : {}) as {
		expectedMessages?: unknown;
		labelName?: unknown;
	};
	const id = Number(m[1]);
	requests.push({ id, kind, body });
	const fail = (status: number, code: string, message: string) => {
		ctx.error(res, status, code, message);
		return true;
	};
	if (typeof body.expectedMessages !== 'number') {
		return fail(422, 'invalid', 'expectedMessages: a number is required');
	}
	// The fixture types `role` loosely; the scenarios hold valid roles.
	const box = (mailboxes() as MailboxDto[]).find((b) => b.id === id);
	if (!box) return fail(404, 'not_found', 'no such mailbox');
	const refused = refusal(box, kind);
	if (refused) return fail(409, 'conflict', refused);
	if (
		[...jobs.values()].some(
			(j) => active(j) && j.accountId === box.accountId && j.mailboxName === box.name
		)
	) {
		return fail(409, 'conflict', 'a job for this folder is still running');
	}
	if (body.expectedMessages !== box.messages) {
		ctx.send(res, 409, {
			error: 'changed',
			message: `the folder changed and now has ${box.messages} messages`,
			messages: box.messages
		});
		return true;
	}
	let labelName: string | null = null;
	if (kind === 'convert') {
		const invalid = labelPathError(body.labelName);
		if (invalid) {
			ctx.send(res, 422, { error: 'invalid', message: invalid, field: 'labelName' });
			return true;
		}
		labelName = (body.labelName as string)
			.split('/')
			.map((s) => s.trim())
			.join('/');
	}
	const job: FolderJobDto = {
		id: nextJob++,
		accountId: box.accountId,
		kind,
		mailboxName: box.name,
		path: box.path,
		labelName,
		phase: 'pending',
		done: 0,
		total: kind === 'convert' ? box.messages : 0,
		error: null
	};
	jobs.set(job.id, job);
	ctx.send(res, 200, { jobId: job.id });
	run(ctx, job, box);
	return true;
}

/** Test hooks for the folder jobs. */
export async function folderMock(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	const body = async <T>() => JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as T;
	if (url.pathname === '/__mock/folder-jobs' && req.method === 'POST') {
		const b = await body<{ mode?: RunMode; messages?: number; hold?: boolean }>();
		runMode = b.mode ?? 'ok';
		liveMessages = b.messages ?? 0;
		hold = b.hold ?? false;
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname === '/__mock/folder-jobs/release' && req.method === 'POST') {
		hold = false;
		for (const start of held.splice(0)) start();
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname === '/__mock/folders' && req.method === 'GET') {
		ctx.send(res, 200, { requests, jobs: [...jobs.values()] });
		return true;
	}
	if (url.pathname === '/__mock/mailbox-messages' && req.method === 'POST') {
		const { id, messages } = await body<{ id: number; messages: number }>();
		setMailboxMessages(id, messages);
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname === '/__mock/mailbox-unread' && req.method === 'POST') {
		const { id, unread } = await body<{ id: number; unread: number }>();
		setMailboxUnread(id, unread);
		ctx.send(res, 204, '');
		return true;
	}
	if (url.pathname === '/__mock/archive-mode' && req.method === 'POST') {
		setArchiveMode((await body<{ mode?: ArchiveModeDto }>()).mode ?? 'move_archive');
		ctx.send(res, 204, '');
		return true;
	}
	return false;
}
