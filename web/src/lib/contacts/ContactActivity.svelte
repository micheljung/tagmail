<script lang="ts">
	import type { EventInstanceDto, ThreadRowDto } from '@tagmail/api-types';
	import { eventDays } from '../calendar/views';
	import { untrack } from 'svelte';
	import { listDate, senderLine } from '../format';
	import { calendars } from '../stores';
	import { api } from '../transport';
	import Icon from '../ui/Icon.svelte';
	import { upcomingWith } from './activity';
	import { mailQuery } from './contacts';

	let { emails }: { emails: readonly string[] } = $props();

	const RECENT = 5;
	const when = new Intl.DateTimeFormat(undefined, {
		weekday: 'short',
		day: 'numeric',
		month: 'short',
		hour: 'numeric',
		minute: '2-digit'
	});
	const day = new Intl.DateTimeFormat(undefined, {
		weekday: 'short',
		day: 'numeric',
		month: 'short',
		timeZone: 'UTC'
	});

	let threads = $state<ThreadRowDto[] | null>(null);
	let threadsFailed = $state(false);
	let events = $state<EventInstanceDto[] | null>(null);
	let eventsFailed = $state(false);

	const key = $derived(JSON.stringify(emails));
	const query = $derived(mailQuery(emails));

	$effect(() => {
		const wanted = JSON.parse(key) as string[];
		const ctl = new AbortController();
		threads = null;
		events = null;
		threadsFailed = false;
		eventsFailed = false;
		if (wanted.length === 0) return;
		untrack(() => {
			void loadThreads(mailQuery(wanted), ctl.signal);
			void loadEvents(wanted, ctl.signal);
		});
		return () => ctl.abort();
	});

	async function loadThreads(q: string, signal: AbortSignal) {
		try {
			const index = await api.viewIndex(`search:${q}`, signal);
			const ids = [...index.ids.slice(0, RECENT)];
			const found = ids.length ? (await api.threads(ids, signal)).threads : [];
			if (!signal.aborted) threads = found;
		} catch {
			if (!signal.aborted) threadsFailed = true;
		}
	}

	async function loadEvents(wanted: string[], signal: AbortSignal) {
		try {
			if (!calendars.loaded) await calendars.load();
			if (calendars.calendars.length === 0) return;
			const found = await upcomingWith(
				wanted,
				Math.floor(Date.now() / 1000),
				{
					events: (from, to, s) => api.calendarEvents(from, to, [], s),
					detail: (e, s) => api.calendarEvent(e.accountId, e.href, e.recurrenceId, s)
				},
				signal
			);
			if (!signal.aborted) events = found;
		} catch {
			if (!signal.aborted) eventsFailed = true;
		}
	}

	const eventTime = (e: EventInstanceDto) =>
		e.allDay ? day.format(new Date(e.start * 1000)) : when.format(new Date(e.start * 1000));
</script>

{#if emails.length > 0}
	<section class="card" aria-labelledby="recent-title">
		<div class="head">
			<h2 id="recent-title">Recent conversations</h2>
			<a class="more" href="/search?q={encodeURIComponent(query)}">See all</a>
		</div>
		{#if threads === null && !threadsFailed}
			<p class="muted" role="status">Looking for mail…</p>
		{:else if threadsFailed}
			<p class="muted">Conversations couldn't load.</p>
		{:else if threads && threads.length === 0}
			<p class="muted">No conversations yet.</p>
		{:else if threads}
			<ul class="items">
				{#each threads as t (t.id)}
					<li>
						<a href="/thread/{t.id}">
							<span class="what">
								<strong>{t.subject || '(no subject)'}</strong>
								<span>{senderLine(t.senders)} — {t.snippet}</span>
							</span>
							<time datetime={new Date(t.lastDate * 1000).toISOString()}>
								{listDate(t.lastDate)}
							</time>
						</a>
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	{#if events === null && !eventsFailed && (!calendars.loaded || calendars.calendars.length > 0)}
		<section class="card" aria-labelledby="events-title">
			<h2 id="events-title">Upcoming events</h2>
			<p class="muted" role="status">Looking for events…</p>
		</section>
	{:else if events && events.length > 0}
		<section class="card" aria-labelledby="events-title">
			<h2 id="events-title">Upcoming events</h2>
			<ul class="items">
				{#each events as e (`${e.accountId}:${e.href}:${e.start}`)}
					<li>
						<a href="/calendar?view=day&date={eventDays(e)[0]}">
							<span class="badge" aria-hidden="true"><Icon name="calendar" size={18} /></span>
							<span class="what">
								<strong>{e.summary?.trim() || 'Untitled event'}</strong>
								{#if e.location}<span>{e.location}</span>{/if}
							</span>
							<time datetime={new Date(e.start * 1000).toISOString()}>{eventTime(e)}</time>
						</a>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
{/if}

<style>
	.card {
		margin-top: 16px;
		padding: 14px 8px 8px;
		border: 1px solid var(--line);
		border-radius: var(--radius-lg);
	}

	.head {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 12px;
	}

	h2 {
		margin: 0 12px 6px;
		font-size: 15px;
		font-weight: 650;
	}

	.more {
		margin-right: 12px;
		font-size: 13px;
		font-weight: 600;
		text-decoration: none;
	}

	.more:hover {
		text-decoration: underline;
	}

	.muted {
		margin: 4px 12px 8px;
		color: var(--muted);
		font-size: 13px;
	}

	.items {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.items a {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 52px;
		padding: 8px 12px;
		border-radius: 10px;
		color: var(--ink);
		text-decoration: none;
	}

	.items a:hover {
		background: var(--hover);
	}

	.what {
		display: grid;
		flex: 1;
		min-width: 0;
	}

	.what > * {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.what strong {
		font-weight: 600;
	}

	.what span {
		color: var(--muted);
		font-size: 13px;
	}

	time {
		flex: none;
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 12px;
	}

	.badge {
		display: grid;
		flex: none;
		place-items: center;
		width: 34px;
		height: 34px;
		border-radius: 10px;
		background: var(--accent-soft);
		color: var(--accent);
	}
</style>
