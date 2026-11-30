<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { APP_NAME } from '#lib/document-title.ts';
	import { accounts } from '#lib/stores/index.ts';
	import { api } from '#lib/transport/index.ts';
	import AuthCard from '#lib/ui/AuthCard.svelte';
	import { callbackErrorText, oauthErrorText } from '#lib/ui/oauth.ts';
	import { onMount } from 'svelte';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	let error = $state<string | null>(null);
	onMount(async () => {
		const initial = data.params;
		if (initial.kind !== 'finish') {
			error = callbackErrorText(initial);
			return;
		}
		// The code is single use and must not linger in the address bar or history.
		history.replaceState(history.state, '', page.url.pathname);
		try {
			await api.finishGoogleOauth({ code: initial.code, state: initial.state });
			await accounts.load();
			await goto('/settings/accounts', { replace: true });
		} catch (e) {
			error = oauthErrorText(e);
		}
	});
</script>

<svelte:head>
	<title>Connecting Google · {APP_NAME}</title>
</svelte:head>

<AuthCard
	title="Connecting Google"
	lead={error ? 'The account was not connected.' : 'Finishing sign-in, one moment.'}
>
	{#if error}
		<p class="error" role="alert">{error}</p>
		<a class="btn primary" href="/settings/accounts">Back to accounts</a>
	{/if}
</AuthCard>
