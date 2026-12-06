import type { LabelJobDto } from '@tagmail/api-types';
import { SvelteMap } from 'svelte/reactivity';
import type { Api } from '../transport';
import { errorText } from '../ui/errors';
import type { EventHub } from './events.svelte';
import type { NavStore } from './nav.svelte';

export interface JobProgress {
	done: number;
	total: number;
	text: string;
}

/**
 * Running label rename/delete jobs, kept current by `label_job` change
 * events. Settings and the sidebar's label menu share it.
 */
export class LabelJobs {
	/** By job id. */
	readonly jobs = new SvelteMap<number, LabelJobDto>();

	readonly #api: Api;
	readonly #nav: NavStore;
	readonly #onError: (text: string) => void;

	constructor(api: Api, nav: NavStore, onError: (text: string) => void) {
		this.#api = api;
		this.#nav = nav;
		this.#onError = onError;
	}

	/** Loads the jobs and follows their events; returns the unsubscribe. */
	follow(hub: EventHub): () => void {
		void this.load();
		return hub.subscribe({
			changes: (page) => {
				for (const c of page.changes) {
					if (c.entity !== 'label_job' || !c.payload) continue;
					this.track(c.payload as LabelJobDto);
				}
			},
			reset: async () => {
				await this.load();
				return undefined;
			},
			resync: () => void this.load()
		});
	}

	async load(): Promise<void> {
		try {
			const list = await this.#api.labelJobs();
			this.jobs.clear();
			for (const job of list) this.track(job);
		} catch (e) {
			this.#onError(errorText(e));
		}
	}

	track(job: LabelJobDto): void {
		if (job.status === 'running') {
			this.jobs.set(job.id, job);
			return;
		}
		this.jobs.delete(job.id);
		if (job.status === 'failed') {
			this.#onError(
				`Couldn't ${job.kind} “${this.#nav.labelName(job.label)}”: ${job.error ?? 'the server stopped the job'}`
			);
		}
		void this.#nav.load();
	}

	/** The job working on the label shown under `key` (a rename's new key). */
	jobFor(key: string): LabelJobDto | undefined {
		for (const job of this.jobs.values()) if ((job.to ?? job.label) === key) return job;
		return undefined;
	}

	/** Several accounts carry a label: one job each, shown summed. */
	jobsFor(key: string): LabelJobDto[] {
		return [...this.jobs.values()].filter((job) => (job.to ?? job.label) === key);
	}
}

export function progress(list: readonly LabelJobDto[]): JobProgress {
	const done = list.reduce((n, j) => n + j.done, 0);
	const total = list.reduce((n, j) => n + j.total, 0);
	return {
		done,
		total,
		text: total === 0 ? 'Starting…' : `${Math.round((done / total) * 100)}%`
	};
}
