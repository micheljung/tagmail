<script lang="ts">
	import type { ContactDto } from '@tagmail/api-types';
	import Icon from '../ui/Icon.svelte';
	import ContactAvatar from './ContactAvatar.svelte';
	import { groupContacts, matchesQuery } from './contacts';

	let {
		contacts,
		current,
		query = $bindable(''),
		favoritesOnly = false
	}: {
		contacts: readonly ContactDto[];
		current: number | null;
		query?: string;
		favoritesOnly?: boolean;
	} = $props();

	let list = $state<HTMLElement>();

	const shown = $derived(
		contacts.filter((c) => (!favoritesOnly || c.favorite) && matchesQuery(c, query))
	);
	const grouped = $derived(groupContacts(shown));

	/** The one link Tab reaches: the open contact if listed, else the first. */
	const tabStop = $derived(
		shown.some((c) => c.id === current)
			? current
			: (grouped.favorites[0] ?? grouped.groups[0]?.contacts[0])?.id
	);

	/** The contacts in the order they are listed, for j/k. */
	export function order(): ContactDto[] {
		return [...grouped.favorites, ...grouped.groups.flatMap((g) => g.contacts)];
	}

	/** Moves focus into the list: to the open contact, else the first one. */
	/** False when no contact is listed to take focus. */
	export function focusList(): boolean {
		const links = [...(list?.querySelectorAll<HTMLElement>('a[data-contact]') ?? [])];
		const target = links.find((l) => l.getAttribute('aria-current') === 'page') ?? links[0];
		target?.focus();
		return target !== undefined;
	}

	/** Arrow keys, Home and End move between contacts (the list is one tab stop). */
	function onkeydown(e: KeyboardEvent) {
		const links = [...(list?.querySelectorAll<HTMLElement>('a[data-contact]') ?? [])];
		const at = links.indexOf(document.activeElement as HTMLElement);
		if (at === -1) return;
		const to = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: links.length - 1 }[e.key];
		if (to === undefined) return;
		e.preventDefault();
		links[Math.max(0, Math.min(links.length - 1, to))]?.focus();
	}

	const subtitle = (c: ContactDto) =>
		c.emails[0]?.value ?? c.phones[0]?.value ?? [c.title, c.org].filter(Boolean).join(', ');
</script>

{#snippet entry(c: ContactDto)}
	{@const sub = subtitle(c)}
	<li>
		<a
			href="/contacts/{c.id}{favoritesOnly ? '?show=favorites' : ''}"
			data-contact={c.id}
			data-sveltekit-keepfocus
			data-sveltekit-noscroll
			aria-current={c.id === current ? 'page' : undefined}
			tabindex={c.id === tabStop ? 0 : -1}
		>
			<ContactAvatar name={c.name} seed={c.emails[0]?.value ?? c.uid} size={36} />
			<span class="text">
				<span class="name">{c.name}</span>
				{#if sub && sub !== c.name}<span class="sub">{sub}</span>{/if}
			</span>
			{#if c.syncState === 'pending'}<span class="state" title="Saving…">
					<span class="spin" aria-hidden="true"></span><span class="sr-only">Saving</span>
				</span>{:else if c.syncState !== 'synced'}<span class="state problem">
					<Icon
						name="alert"
						size={15}
						label={c.syncState === 'conflict' ? 'Changed elsewhere too' : 'Not saved'}
					/>
				</span>{/if}
			{#if c.favorite}<span class="fav">
					<Icon name="star" size={15} filled label="Favorite" />
				</span>{/if}
		</a>
	</li>
{/snippet}

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<nav class="list" aria-label="Contact list" bind:this={list} {onkeydown}>
	<!-- Mounted throughout, so screen readers announce when the text appears. -->
	<p class="none" role="status">
		{#if shown.length === 0}
			{favoritesOnly && !query.trim() ? 'No favorites yet' : `No contacts match “${query.trim()}”`}
		{/if}
	</p>
	{#if grouped.favorites.length > 0}
		<section aria-labelledby="letter-favorites">
			<h2 id="letter-favorites"><Icon name="star" size={13} filled />Favorites</h2>
			<ul>
				{#each grouped.favorites as c (c.id)}{@render entry(c)}{/each}
			</ul>
		</section>
	{/if}
	{#each grouped.groups as g (g.letter)}
		<section aria-labelledby="letter-{g.letter}">
			<h2 id="letter-{g.letter}">{g.letter}</h2>
			<ul>
				{#each g.contacts as c (c.id)}
					{@render entry(c)}
				{/each}
			</ul>
		</section>
	{/each}
</nav>

<style>
	.list {
		flex: 1;
		min-height: 0;
		padding: 0 8px 96px;
		overflow-y: auto;
		overscroll-behavior: contain;
	}

	section {
		position: relative;
	}

	h2 {
		position: sticky;
		top: 0;
		z-index: 1;
		display: flex;
		align-items: center;
		gap: 6px;
		margin: 0;
		padding: 12px 12px 4px;
		background: var(--surface);
		color: var(--accent);
		font-size: 12px;
		font-weight: 700;
		letter-spacing: 0.06em;
		text-transform: uppercase;
	}

	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	a {
		display: flex;
		align-items: center;
		gap: 14px;
		min-height: 56px;
		padding: 8px 12px;
		border-radius: 12px;
		color: var(--ink);
		text-decoration: none;
	}

	a:hover {
		background: var(--hover);
	}

	a:focus-visible {
		outline-offset: -2px;
	}

	a[aria-current='page'] {
		background: var(--select);
	}

	.text {
		display: grid;
		flex: 1;
		min-width: 0;
	}

	.name,
	.sub {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.name {
		font-weight: 560;
	}

	.sub {
		color: var(--muted);
		font-size: 12.5px;
	}

	.fav {
		flex: none;
		color: var(--star);
	}

	.state {
		display: grid;
		flex: none;
		place-items: center;
		color: var(--muted);
	}

	.state.problem {
		color: var(--danger);
	}

	.spin {
		width: 12px;
		height: 12px;
		border: 2px solid currentColor;
		border-right-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}

	/* Names line up with the page title and the header's search icon. */
	@media (max-width: 720px) {
		.list {
			padding-inline: 4px;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.spin {
			animation: none;
		}
	}

	.none:empty {
		display: none;
	}

	.none {
		margin: 32px 16px;
		color: var(--muted);
		text-align: center;
	}
</style>
