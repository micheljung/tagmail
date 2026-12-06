import type { FolderJobDto, FolderJobPhaseDto, LabelDto, MailboxDto } from '@tagmail/api-types';
import { SvelteMap } from 'svelte/reactivity';
import { findByName } from '../ops/labels';
import type { Api } from '../transport';
import { errorText } from '../ui/errors';
import type { EventHub } from './events.svelte';
import type { JobProgress } from './labelJobs.svelte';

/** What the folder jobs read from the nav store. */
export interface FolderNav {
	readonly mailboxes: readonly MailboxDto[];
	load(): Promise<void>;
}

/** A finished job seen live, with the mailbox it worked on (`null` when unknown). */
export type FolderJobListener = (job: FolderJobDto, mailboxId: number | null) => void;

const ACTIVE: readonly FolderJobPhaseDto[] = ['pending', 'transfer', 'verify', 'delete'];
/** As the server's `valid_label_path`. */
const MAX_LABEL_NAME = 200;

export function isActive(job: FolderJobDto): boolean {
	return ACTIVE.includes(job.phase);
}

/** The live count of a runner's `changed: the server has M messages`, else `null`. */
export function changedCount(error: string | null): number | null {
	const m = error === null ? null : /^changed:\D*(\d+)/.exec(error);
	return m ? Number(m[1]) : null;
}

function messages(n: number): string {
	return `${n} ${n === 1 ? 'message' : 'messages'}`;
}

/** The confirmation of "Delete folder" (AC6): `path` holds `n` messages. */
export function deleteFolderText(path: string, n: number): string {
	return `${path} contains ${messages(n)}. Horde and Thunderbird use this folder for message templates; deleting it removes them for both.`;
}

/** A 409 `changed`: the folder now holds `n` messages. */
export function changedText(n: number): string {
	return `This folder changed and now has ${messages(n)}. Review and confirm again.`;
}

/** What a job is doing or how it ended, for Settings and toasts. */
export function folderJobText(job: FolderJobDto): string {
	const verb = job.kind === 'delete' ? 'Deleting' : 'Converting';
	switch (job.phase) {
		case 'pending':
			return `${verb} on the server · Starting…`;
		case 'transfer':
			return `Converting on the server · ${job.done} of ${messages(job.total)}`;
		case 'verify':
			return 'Converting on the server · Checking the labels…';
		case 'delete':
			return 'Deleting the folder on the server…';
		case 'done':
			return job.kind === 'delete'
				? `Deleted folder ${job.path}`
				: `Converted ${job.path} to the label ${job.labelName ?? job.path}`;
		case 'kept':
			return `Kept folder ${job.path}: ${job.error ?? 'it changed during the conversion'}. Messages already labeled stay in Archive.`;
		case 'failed': {
			const live = changedCount(job.error);
			if (live !== null) {
				return `Nothing was deleted: the folder changed on the server (${messages(live)}). Try again.`;
			}
			return `Couldn't ${job.kind} ${job.path}: ${job.error ?? 'the server stopped the job'}`;
		}
	}
}

export function folderProgress(job: FolderJobDto): JobProgress {
	return { done: job.done, total: job.total, text: folderJobText(job) };
}

/**
 * The label name a convert would create, as the server's
 * `valid_label_path` normalizes it (each `/`-segment trimmed), or why it
 * is not one.
 */
export function labelPath(name: string): { name: string } | { error: string } {
	if (!name.trim()) return { error: 'Enter a label name.' };
	const segments = name.split('/').map((s) => s.trim());
	if (segments.some((s) => !s)) {
		return { error: 'A label name can’t have an empty part: remove the extra “/”.' };
	}
	const path = segments.join('/');
	if ([...path].length > MAX_LABEL_NAME) {
		return { error: `A label name can have at most ${MAX_LABEL_NAME} characters.` };
	}
	return { name: path };
}

/** The existing label a convert to `name` merges into. */
export function mergeTarget(name: string, labels: readonly LabelDto[]): LabelDto | undefined {
	const path = labelPath(name);
	return 'name' in path ? findByName(labels, path.name) : undefined;
}

/**
 * Folder delete and convert-to-label jobs, from `GET /api/folder-jobs` and
 * kept current by `folder_job` change events. The list holds finished jobs
 * too; a job's mailbox is the account's mailbox with the job's `path`.
 */
export class FolderJobs {
	/** By job id. */
	readonly jobs = new SvelteMap<number, FolderJobDto>();

	readonly #api: Api;
	readonly #nav: FolderNav;
	readonly #onError: (text: string) => void;
	/** Job id → mailbox id, kept after the mailbox is gone from the nav. */
	readonly #mailboxes = new Map<number, number>();
	readonly #listeners = new Set<FolderJobListener>();
	#following = false;

	constructor(api: Api, nav: FolderNav, onError: (text: string) => void) {
		this.#api = api;
		this.#nav = nav;
		this.#onError = onError;
	}

	/**
	 * Follows `folder_job` events from now on (once). The list is loaded by
	 * the views that show it, so the app start sends no extra request.
	 */
	follow(hub: EventHub): void {
		if (this.#following) return;
		this.#following = true;
		hub.subscribe({
			changes: (page) => {
				for (const c of page.changes) {
					if (c.entity === 'folder_job' && c.payload) this.track(c.payload as FolderJobDto);
				}
			},
			reset: async () => {
				if (this.jobs.size > 0) await this.load(true);
				return undefined;
			},
			resync: () => {
				if (this.jobs.size > 0) void this.load(true);
			}
		});
	}

	/** Calls `listener` whenever a job is seen to finish; returns the unsubscribe. */
	onFinish(listener: FolderJobListener): () => void {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	}

	/** `quiet` drops a failure: the app start must not toast while offline. */
	async load(quiet = false): Promise<void> {
		try {
			const list = await this.#api.folderJobs();
			for (const job of list) {
				this.#remember(job);
				// An event may have finished the job while the list was on its way.
				const seen = this.jobs.get(job.id);
				if (!seen || isActive(seen) || !isActive(job)) this.jobs.set(job.id, job);
			}
		} catch (e) {
			if (!quiet) this.#onError(errorText(e));
		}
	}

	/** A job just queued for `mailboxId`; its events may come before the list does. */
	queued(jobId: number, mailboxId: number): void {
		this.#mailboxes.set(jobId, mailboxId);
		void this.load(true);
	}

	/** A job's event: finishing it reloads the folders and tells the listeners. */
	track(job: FolderJobDto): void {
		const before = this.jobs.get(job.id);
		this.#remember(job);
		this.jobs.set(job.id, job);
		if (isActive(job) || (before && !isActive(before))) return;
		void this.#nav.load();
		const mailboxId = this.#mailboxes.get(job.id) ?? null;
		for (const listener of this.#listeners) listener(job, mailboxId);
	}

	/** The newest job of `m`, when it is still running or ended without deleting the folder. */
	jobFor(m: MailboxDto): FolderJobDto | undefined {
		let newest: FolderJobDto | undefined;
		for (const job of this.jobs.values()) {
			if (job.accountId !== m.accountId || job.path !== m.path) continue;
			if (!newest || job.id > newest.id) newest = job;
		}
		return newest && newest.phase !== 'done' ? newest : undefined;
	}

	/** Whether a job still works on `m`. */
	busy(m: MailboxDto): boolean {
		const job = this.jobFor(m);
		return !!job && isActive(job);
	}

	#remember(job: FolderJobDto): void {
		if (this.#mailboxes.has(job.id)) return;
		const box = this.#nav.mailboxes.find(
			(m) => m.accountId === job.accountId && m.path === job.path
		);
		if (box) this.#mailboxes.set(job.id, box.id);
	}
}
