<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ContactEditor from '#lib/contacts/ContactEditor.svelte';
	import { formOf, newContactOf } from '#lib/contacts/contacts.ts';
	import { APP_NAME } from '#lib/document-title.ts';
	import { contacts, toasts } from '#lib/stores/index.ts';

	/** `?name=&email=` prefill the form, e.g. from a message's sender. */
	let form = $state(
		formOf(null, {
			name: page.url.searchParams.get('name'),
			email: page.url.searchParams.get('email') ?? undefined
		})
	);

	async function save() {
		const created = await contacts.create(newContactOf(form));
		toasts.show(`Added ${created.name} to contacts`);
		await goto(`/contacts/${created.id}`, { replace: true });
	}

	function cancel() {
		if ((page.state.appIndex ?? 0) > 0) history.back();
		else void goto('/contacts');
	}
</script>

<svelte:head>
	<title>New contact · {APP_NAME}</title>
</svelte:head>

<div class="scroll">
	<ContactEditor bind:form title="New contact" seed="new" onsave={save} oncancel={cancel} />
</div>

<style>
	.scroll {
		height: 100%;
		overflow-y: auto;
	}
</style>
