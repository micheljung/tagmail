<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ContactList from '#lib/contacts/ContactList.svelte';
	import ContactsSetup from '#lib/contacts/ContactsSetup.svelte';
	import TransferMenu from '#lib/contacts/TransferMenu.svelte';
	import { shortcuts } from '#lib/shortcuts/index.ts';
	import { accounts, contacts } from '#lib/stores/index.ts';
	import { api, isDesktop } from '#lib/transport/index.ts';
	import type { CarddavSettingsDto } from '@tagmail/api-types';
	import { errorText } from '#lib/ui/errors.ts';
	import Icon from '#lib/ui/Icon.svelte';
	import { onMount } from 'svelte';
	import type { LayoutProps } from './$types';

	let { children }: LayoutProps = $props();

	let query = $state('');
	let search = $state<HTMLInputElement>();
	let listView = $state<ContactList>();
	let transfer = $state<TransferMenu>();

	const current = $derived(page.params.id ? Number(page.params.id) : null);
	/** A contact or the new-contact form is open; phones show it instead of the list. */
	const detail = $derived(page.url.pathname !== '/contacts');
	const favoritesOnly = $derived(page.url.searchParams.get('show') === 'favorites');
	const listQuery = $derived(favoritesOnly ? '?show=favorites' : '');
	const empty = $derived(contacts.loaded && contacts.contacts.length === 0);
	const allHidden = $derived(!empty && contacts.shown.length === 0);
	/** Nothing to list or add until an address book is connected. */
	const setup = $derived.by(() => {
		if (!contacts.loaded) return null;
		if (!contacts.configured) return 'unconfigured' as const;
		if (contacts.books.length === 0) return 'no-books' as const;
		return null;
	});
	const canAdd = $derived(contacts.loaded && contacts.writableBooks.length > 0);

	/** Accounts whose address book server is failing, for a banner above the list. */
	let failing = $state<{ accountId: number; settings: CarddavSettingsDto }[]>([]);
	let checkedFor = '';
	$effect(() => {
		const ids = accounts.accounts.map((a) => a.id);
		const key = ids.join(',');
		if (!contacts.configured || key === checkedFor) return;
		checkedFor = key;
		void Promise.all(
			ids.map((id) =>
				api.carddavSettings(id).then(
					(settings) => ({ accountId: id, settings }),
					() => null
				)
			)
		).then((all) => {
			failing = all.filter((f) => f !== null && f.settings.status === 'error') as typeof failing;
		});
	});

	onMount(() => {
		// The desktop's event stream carries no contacts: it refetches on every visit.
		const refresh = contacts.loaded && isDesktop() ? contacts.load() : contacts.ensure();
		void refresh.catch(() => undefined);
		return shortcuts.push((action) => {
			switch (action) {
				case 'search':
					if (!search) return false;
					search.focus();
					search.select();
					return true;
				case 'next':
				case 'previous':
					return stepContact(action === 'next' ? 1 : -1);
				case 'back':
					if (!detail) return false;
					void goto(`/contacts${listQuery}`);
					return true;
				case 'open':
					listView?.focusList();
					return true;
				default:
					return false;
			}
		});
	});

	function stepContact(delta: 1 | -1): boolean {
		const order = listView?.order() ?? [];
		if (order.length === 0) return false;
		const at = order.findIndex((c) => c.id === current);
		const next = order[at === -1 ? 0 : Math.max(0, Math.min(order.length - 1, at + delta))];
		void goto(`/contacts/${next.id}${listQuery}`, { replace: current !== null, reset: false });
		return true;
	}

	function onsearchkey(e: KeyboardEvent) {
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			listView?.focusList();
		} else if (e.key === 'Escape' && query) {
			e.preventDefault();
			e.stopPropagation();
			query = '';
		}
	}
</script>

<div class="host">
	<div class="contacts" class:detail>
		<section class="list-pane" aria-label="Contacts">
			<header>
				<div class="title">
					<h1>{favoritesOnly ? 'Favorites' : 'Contacts'}</h1>
					{#if contacts.loaded && !setup}<span class="count">{contacts.shown.length}</span>{/if}
					<span class="spacer"></span>
					{#if contacts.configured}<TransferMenu bind:this={transfer} />{/if}
				</div>
				{#if !empty && !setup}
					<label class="search">
						<Icon name="search" size={18} />
						<input
							bind:this={search}
							bind:value={query}
							type="search"
							placeholder="Search contacts"
							aria-label="Search contacts"
							autocomplete="off"
							spellcheck="false"
							onkeydown={onsearchkey}
						/>
					</label>
				{/if}
			</header>
			{#each failing as f (f.accountId)}
				<p class="failing" role="alert">
					<Icon name="alert" size={16} />
					<span>
						Contacts couldn't sync with {f.settings.confirmedHost ??
							'your address book server'}{accounts.multi
							? ` (${accounts.name(f.accountId)})`
							: ''}{f.settings.lastError ? `: ${f.settings.lastError}` : ''}. Changes are kept and
						sent when it works again.
						<a href="/settings/accounts/{f.accountId}#carddav-title">Check settings</a>
					</span>
				</p>
			{/each}
			{#if setup}
				<ContactsSetup reason={setup} />
			{:else if contacts.loaded && empty}
				<div class="empty">
					<span class="mark" aria-hidden="true"><Icon name="contacts" size={40} /></span>
					<h2>Your address book is empty</h2>
					<p>Add the people you write to, or bring them over from another app as a vCard file.</p>
					{#if canAdd}
						<div class="cta">
							<a class="btn primary" href="/contacts/new">
								<Icon name="personAdd" size={18} />New contact
							</a>
							<button class="btn" onclick={() => transfer?.chooseImport()}>
								<Icon name="upload" size={18} />Import vCard…
							</button>
						</div>
					{/if}
				</div>
			{:else if contacts.loaded && allHidden}
				<div class="empty">
					<span class="mark" aria-hidden="true"><Icon name="contacts" size={40} /></span>
					<h2>Every address book is hidden</h2>
					<p>Turn an address book on in the sidebar to see its contacts here.</p>
				</div>
			{:else if contacts.loaded}
				<ContactList
					bind:this={listView}
					bind:query
					contacts={contacts.shown}
					{current}
					{favoritesOnly}
				/>
			{:else if contacts.error}
				<div class="empty" role="alert">
					<p>Contacts couldn't load: {errorText(contacts.error)}</p>
					<button class="btn" onclick={() => void contacts.load().catch(() => undefined)}>
						Try again
					</button>
				</div>
			{:else}
				<ul class="skeleton" aria-label="Loading contacts">
					{#each [0, 1, 2, 3, 4, 5] as i (i)}<li></li>{/each}
				</ul>
			{/if}
			{#if !detail && canAdd}
				<a class="fab" href="/contacts/new" aria-label="New contact">
					<Icon name="personAdd" size={22} />
				</a>
			{/if}
		</section>
		<section class="detail-pane">
			{@render children()}
		</section>
	</div>
</div>

<style>
	.host {
		display: flex;
		min-height: 0;
		container-type: inline-size;
	}

	.contacts {
		display: grid;
		flex: 1;
		grid-template-columns: minmax(300px, 380px) minmax(0, 1fr);
		grid-template-rows: minmax(0, 1fr);
		min-width: 0;
		min-height: 0;
	}

	.list-pane,
	.detail-pane {
		position: relative;
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
	}

	.list-pane {
		border-right: 1px solid var(--line);
	}

	header {
		display: grid;
		gap: 10px;
		padding: 14px 16px 8px 20px;
	}

	.title {
		display: flex;
		align-items: center;
		gap: 10px;
	}

	h1 {
		margin: 0;
		font-size: 20px;
		font-weight: 600;
		letter-spacing: -0.01em;
	}

	.count {
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 12px;
	}

	.spacer {
		flex: 1;
	}

	.btn {
		text-decoration: none;
	}

	.search {
		display: flex;
		align-items: center;
		gap: 10px;
		height: 40px;
		padding: 0 14px;
		border-radius: 999px;
		background: var(--surface-2);
		color: var(--muted);
	}

	.search:focus-within {
		outline: 2px solid var(--accent);
		outline-offset: -1px;
		background: var(--surface);
	}

	.search input {
		flex: 1;
		min-width: 0;
		height: 100%;
		border: 0;
		outline: none;
		background: transparent;
		color: var(--ink);
	}

	.empty {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 10px;
		padding: 48px 28px;
		color: var(--muted);
		text-align: center;
	}

	.empty h2 {
		margin: 6px 0 0;
		color: var(--ink);
		font-size: 17px;
		font-weight: 620;
	}

	.empty p {
		max-width: 34ch;
		margin: 0;
	}

	.mark {
		display: grid;
		place-items: center;
		width: 84px;
		height: 84px;
		border-radius: 50%;
		background: var(--accent-soft);
		color: var(--accent);
	}

	.cta {
		display: flex;
		flex-wrap: wrap;
		justify-content: center;
		gap: 10px;
		margin-top: 8px;
	}

	.failing {
		display: flex;
		align-items: flex-start;
		gap: 8px;
		margin: 4px 16px 8px 20px;
		padding: 8px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
		font-size: 13px;
	}

	.failing span {
		color: var(--ink-2);
	}

	.failing a {
		color: var(--accent);
	}

	.skeleton {
		margin: 0;
		padding: 8px 20px;
		list-style: none;
	}

	.skeleton li {
		height: 40px;
		margin: 16px 0;
		border-radius: 10px;
		background: linear-gradient(90deg, var(--line) 0%, var(--hover) 50%, var(--line) 100%);
		background-size: 200% 100%;
		animation: shimmer 1.2s linear infinite;
		opacity: 0.6;
	}

	@keyframes shimmer {
		to {
			background-position: -200% 0;
		}
	}

	.fab {
		display: none;
	}

	@container (max-width: 760px) {
		.contacts {
			grid-template-columns: minmax(0, 1fr);
		}

		.list-pane {
			border-right: 0;
		}

		.detail .list-pane,
		.contacts:not(.detail) .detail-pane {
			display: none;
		}
	}

	@media (max-width: 720px) {
		.search {
			height: 44px;
		}

		.fab {
			position: fixed;
			right: calc(16px + env(safe-area-inset-right));
			bottom: calc(16px + env(safe-area-inset-bottom));
			z-index: 20;
			display: grid;
			place-items: center;
			width: 56px;
			height: 56px;
			border-radius: 16px;
			background: var(--accent-soft);
			color: var(--accent);
			box-shadow: var(--shadow);
		}
	}
</style>
