<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ContactDetail from '#lib/contacts/ContactDetail.svelte';
	import ContactEditor from '#lib/contacts/ContactEditor.svelte';
	import { formOf, patchOf, type ContactForm } from '#lib/contacts/contacts.ts';
	import { APP_NAME } from '#lib/document-title.ts';
	import { contacts, toasts } from '#lib/stores/index.ts';
	import { TOAST_MS } from '#lib/stores/toasts.svelte.ts';
	import type { ContactDto } from '@tagmail/api-types';
	import { errorText } from '#lib/ui/errors.ts';
	import { tick } from 'svelte';

	const id = $derived(Number(page.params.id));
	/** A new contact gets its server id once it lands; the address follows. */
	const realId = $derived(contacts.realId(id));
	const contact = $derived(contacts.get(id) ?? contacts.get(realId));
	/**
	 * An id the list does not have yet (a contact that landed before the
	 * change feed connected, or one made in another tab) is looked up once
	 * by reloading the list before the page says it is gone.
	 */
	let checked = $state<number | null>(null);
	$effect(() => {
		if (!contacts.loaded || contact || checked === id) return;
		const looking = id;
		void contacts
			.load()
			.catch(() => undefined)
			.finally(() => (checked = looking));
	});
	const editing = $derived(page.url.searchParams.has('edit'));

	let form = $state<ContactForm | null>(null);
	/** The contact as the form was filled from it: only what the player changed since is sent. */
	let base: ContactDto | null = null;
	/** The contact and mode `form` was filled for; live updates must not reset typing. */
	let formFor = $state<string | null>(null);

	$effect(() => {
		if (realId === id) return;
		void goto(`/contacts/${realId}${page.url.search}`, {
			replace: true,
			reset: false
		});
	});

	$effect(() => {
		// By uid: the same contact landing under its server id keeps what is being typed.
		const key = `${contact?.uid ?? id}:${editing}`;
		if (!editing) {
			formFor = null;
			return;
		}
		if (!contact || formFor === key) return;
		form = formOf(contact);
		base = contact;
		formFor = key;
	});

	function setEditing(on: boolean) {
		const url = new URL(page.url.href);
		if (on) url.searchParams.set('edit', '1');
		else url.searchParams.delete('edit');
		void goto(url.pathname + url.search, {
			replace: true,
			reset: false
		}).then(async () => {
			if (on) return;
			await tick();
			document.querySelector<HTMLElement>('.detail h1')?.focus();
		});
	}

	async function save() {
		if (!contact || !form || !base) return;
		const change = patchOf(form, base);
		const saved =
			Object.keys(change).length > 0 ? await contacts.update(contact.id, change) : contact;
		toasts.show(`Saved ${saved.name}`);
		setEditing(false);
	}

	function toggleFavorite() {
		if (!contact) return;
		contacts
			.update(contact.id, { favorite: !contact.favorite })
			.catch((e: unknown) => toasts.show(errorText(e), { tone: 'error' }));
	}

	async function remove() {
		if (!contact) return;
		const gone = contact;
		const undo = contacts.removeLater(gone.id, TOAST_MS, (e) =>
			toasts.show(`Couldn't delete ${gone.name}: ${errorText(e)}`, { tone: 'error' })
		);
		await goto('/contacts', { replace: true });
		toasts.show(`Deleted ${gone.name}`, {
			key: `contact-deleted-${gone.id}`,
			duration: TOAST_MS,
			actions: [
				{
					label: 'Undo',
					run: () => {
						undo();
						toasts.show(`Restored ${gone.name}`, { key: `contact-deleted-${gone.id}` });
						void goto(`/contacts/${contacts.realId(gone.id)}`);
					}
				}
			]
		});
	}
</script>

<svelte:head>
	<title>{contact?.name ?? 'Contact'} · {APP_NAME}</title>
</svelte:head>

{#if contact && editing && form && contacts.writable(contact)}
	{#key contact.uid}
		<div class="scroll">
			<ContactEditor
				bind:form
				title="Edit contact"
				seed={contact.uid}
				onsave={save}
				oncancel={() => setEditing(false)}
			/>
		</div>
	{/key}
{:else if contact}
	<ContactDetail
		{contact}
		onedit={() => setEditing(true)}
		ondelete={remove}
		onfavorite={toggleFavorite}
	/>
{:else if contacts.loaded && checked === id}
	<div class="missing">
		<p>This contact doesn't exist any more.</p>
		<a class="btn" href="/contacts">All contacts</a>
	</div>
{/if}

<style>
	.scroll {
		height: 100%;
		overflow-y: auto;
	}

	.missing {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 12px;
		height: 100%;
		color: var(--muted);
	}

	.btn {
		text-decoration: none;
	}
</style>
