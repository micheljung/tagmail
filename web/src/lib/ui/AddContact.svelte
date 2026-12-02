<script lang="ts">
	import { goto } from '$app/navigation';
	import type { AddressDto } from '@tagmail/api-types';
	import { composer } from '../compose/composer.svelte';
	import { newContactFrom } from '../contacts/contacts';
	import { contacts, toasts } from '../stores';
	import { errorText } from './errors';
	import Icon from './Icon.svelte';

	/** "View contact" for a known address, else a one-click "Add to contacts". */
	let { address }: { address: AddressDto } = $props();

	let busy = $state(false);
	const known = $derived(contacts.byEmail(address.email));
	const mine = $derived(
		composer.identities.some((i) => i.address.toLowerCase() === address.email.toLowerCase())
	);
	const who = $derived(address.name?.trim() || address.email);

	async function add() {
		busy = true;
		try {
			await contacts.ensure();
			const existing = contacts.byEmail(address.email);
			const saved = existing ?? (await contacts.create(newContactFrom(address)));
			toasts.show(`Added ${saved.name} to contacts`, {
				actions: [
					{
						label: 'Edit',
						run: () => void goto(`/contacts/${contacts.realId(saved.id)}?edit=1`)
					}
				]
			});
		} catch (e) {
			toasts.show(`Couldn't add ${who} to contacts: ${errorText(e)}`, { tone: 'error' });
		} finally {
			busy = false;
		}
	}
</script>

{#if known}
	<a class="pill" href="/contacts/{known.id}" title="Open {known.name} in contacts">
		<Icon name="contacts" size={15} />View contact
	</a>
{:else if busy}
	<!-- Shown at once: the server queues the contact and answers right after. -->
	<span class="pill" role="status"><Icon name="check" size={15} />Adding…</span>
{:else if contacts.loaded && contacts.writableBooks.length > 0 && !mine}
	<button class="pill" onclick={add} title="Add {who} to contacts">
		<Icon name="personAdd" size={15} />Add to contacts
	</button>
{/if}

<style>
	.pill {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		height: 28px;
		padding: 0 12px 0 10px;
		border: 1px solid var(--line-strong);
		border-radius: 999px;
		background: var(--surface);
		color: var(--ink-2);
		font-size: 12.5px;
		font-weight: 600;
		text-decoration: none;
		cursor: pointer;
	}

	.pill:hover {
		background: var(--hover);
		color: var(--ink);
	}

	.pill:disabled {
		opacity: 0.6;
		cursor: default;
	}

	@media (pointer: coarse), (max-width: 720px) {
		.pill {
			height: 36px;
		}
	}
</style>
