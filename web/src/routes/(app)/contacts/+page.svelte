<script lang="ts">
	import { APP_NAME } from '#lib/document-title.ts';
	import { contacts } from '#lib/stores/index.ts';
	import Icon from '#lib/ui/Icon.svelte';
</script>

<svelte:head>
	<title>Contacts · {APP_NAME}</title>
</svelte:head>

{#if contacts.contacts.length > 0}
	<div class="placeholder">
		<Icon name="contacts" size={36} />
		<span>Select a contact</span>
	</div>
{/if}

<style>
	.placeholder {
		display: flex;
		flex: 1;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 10px;
		color: var(--faint);
	}
</style>
