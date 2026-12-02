<script lang="ts">
	import { accounts } from '../stores';
	import Icon from '../ui/Icon.svelte';

	/**
	 * Why there is nothing to show or save: no address book connected, or
	 * the connected server has none.
	 */
	let { reason }: { reason: 'unconfigured' | 'no-books' } = $props();

	const settings = $derived.by(() => {
		const first = accounts.accounts[0];
		if (accounts.multi || !first) return '/settings/accounts';
		return `/settings/accounts/${first.id}#carddav-title`;
	});
</script>

<div class="setup" data-setup={reason}>
	<span class="mark" aria-hidden="true"><Icon name="contacts" size={40} /></span>
	{#if reason === 'unconfigured'}
		<h2>Connect an address book</h2>
		<p>
			Tagmail keeps your contacts in your mail provider's address book (CardDAV), so they are the
			same on your phone and in your other apps.
		</p>
		<a class="btn primary" href={settings}>
			<Icon name="contacts" size={18} />Connect an address book
		</a>
	{:else}
		<h2>No address book on your server yet</h2>
		<p>
			Tagmail is connected, but your server has no address book to keep contacts in. Create one in
			your provider's webmail, then look again in settings.
		</p>
		<a class="btn" href={settings}><Icon name="settings" size={18} />Contacts settings</a>
	{/if}
</div>

<style>
	.setup {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 10px;
		padding: 48px 28px;
		color: var(--muted);
		text-align: center;
	}

	h2 {
		margin: 6px 0 0;
		color: var(--ink);
		font-size: 17px;
		font-weight: 620;
	}

	p {
		max-width: 36ch;
		margin: 0 0 8px;
	}

	.btn {
		text-decoration: none;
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
</style>
