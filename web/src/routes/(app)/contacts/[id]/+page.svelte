<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ContactDetail from '#lib/contacts/ContactDetail.svelte';
	import ContactEditor from '#lib/contacts/ContactEditor.svelte';
	import { formOf, newContactCopy, patchOf, type ContactForm } from '#lib/contacts/contacts.ts';
	import { APP_NAME } from '#lib/document-title.ts';
	import { contacts, toasts } from '#lib/stores/index.ts';
	import { errorText } from '#lib/ui/errors.ts';
	import { tick } from 'svelte';

	const id = $derived(Number(page.params.id));
	const contact = $derived(contacts.get(id));
	const editing = $derived(page.url.searchParams.has('edit'));

	let form = $state<ContactForm | null>(null);
	/** The contact and mode `form` was filled for; live updates must not reset typing. */
	let formFor = $state<string | null>(null);

	$effect(() => {
		const key = `${id}:${editing}`;
		if (!editing) {
			formFor = null;
			return;
		}
		if (!contact || formFor === key) return;
		form = formOf(contact);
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
		if (!contact || !form) return;
		const change = patchOf(form, contact);
		if (Object.keys(change).length > 0) await contacts.update(contact.id, change);
		toasts.show(`Saved ${contacts.get(contact.id)?.name ?? contact.name}`);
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
		try {
			await contacts.remove(gone.id);
		} catch (e) {
			toasts.show(`Couldn't delete ${gone.name}: ${errorText(e)}`, { tone: 'error' });
			return;
		}
		await goto('/contacts', { replace: true });
		toasts.show(`Deleted ${gone.name}`, {
			key: `contact-deleted-${gone.id}`,
			actions: [{ label: 'Undo', run: () => void restore(gone) }]
		});
	}

	async function restore(gone: NonNullable<typeof contact>) {
		try {
			const back = await contacts.create(newContactCopy(gone));
			toasts.show(`Restored ${back.name}`, { key: `contact-deleted-${gone.id}` });
			await goto(`/contacts/${back.id}`);
		} catch (e) {
			toasts.show(`Couldn't restore ${gone.name}: ${errorText(e)}`, { tone: 'error' });
		}
	}
</script>

<svelte:head>
	<title>{contact?.name ?? 'Contact'} · {APP_NAME}</title>
</svelte:head>

{#if contact && editing && form}
	{#key contact.id}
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
{:else if contacts.loaded}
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
