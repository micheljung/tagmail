<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ContactEditor from '#lib/contacts/ContactEditor.svelte';
	import { bookKey, bookName, formOf, newContactOf } from '#lib/contacts/contacts.ts';
	import { APP_NAME } from '#lib/document-title.ts';
	import { accounts, contacts, toasts } from '#lib/stores/index.ts';

	/** `?name=&email=` prefill the form, e.g. from a message's sender. */
	let form = $state(
		formOf(null, {
			name: page.url.searchParams.get('name'),
			email: page.url.searchParams.get('email') ?? undefined
		})
	);
	/** The chosen address book's key; empty: the default one. */
	let chosen = $state('');

	const books = $derived(accounts.inOrder(contacts.writableBooks));
	const destination = $derived(
		books.find((b) => bookKey(b) === chosen) ?? contacts.defaultBook ?? undefined
	);
	const label = (b: (typeof books)[number]) =>
		accounts.multi ? `${bookName(b)} (${accounts.name(b.accountId)})` : bookName(b);

	// Nowhere to save it: the list explains why and how to connect a book.
	$effect(() => {
		if (contacts.loaded && books.length === 0) void goto('/contacts', { replace: true });
	});

	async function save() {
		const created = await contacts.create(newContactOf(form), destination);
		toasts.show(`Added ${created.name} to contacts`);
		await goto(`/contacts/${contacts.realId(created.id)}`, { replace: true });
	}

	function cancel() {
		if ((page.state.appIndex ?? 0) > 0) history.back();
		else void goto('/contacts');
	}
</script>

<svelte:head>
	<title>New contact · {APP_NAME}</title>
</svelte:head>

{#if books.length > 0 || !contacts.loaded}
	<div class="scroll">
		<ContactEditor bind:form title="New contact" seed="new" onsave={save} oncancel={cancel}>
			{#snippet target()}
				{#if books.length > 1}
					<label class="book">
						<span>Saves to</span>
						<select
							value={destination ? bookKey(destination) : ''}
							onchange={(e) => (chosen = e.currentTarget.value)}
							aria-label="Address book"
						>
							{#each books as b (bookKey(b))}
								<option value={bookKey(b)}>{label(b)}</option>
							{/each}
						</select>
					</label>
				{/if}
			{/snippet}
		</ContactEditor>
	</div>
{/if}

<style>
	.scroll {
		height: 100%;
		overflow-y: auto;
	}

	.book {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 10px;
		color: var(--muted);
		font-size: 13.5px;
	}

	select {
		height: 36px;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
		font-size: 14px;
	}
</style>
