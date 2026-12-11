<script lang="ts">
	import '../app.css';
	import { dev } from '$app/env';
	import { afterNavigate, goto, replaceState } from '$app/navigation';
	import { page } from '$app/state';
	import favicon from '#lib/assets/favicon.svg';
	import { composer } from '#lib/compose/composer.svelte.ts';
	import { parseMailto } from '#lib/compose/mailto.ts';
	import { desktop, mailtoDraft } from '#lib/desktop/desktop.svelte.ts';
	import { connectivity } from '#lib/pwa/connectivity.svelte.ts';
	import { registerServiceWorker, shareRegistration, shouldRegister } from '#lib/pwa/register.ts';
	import { pushEnv, pushSyncer, syncPush, unsubscribeQuietly } from '#lib/push/client.ts';
	import { pushPrefs } from '#lib/push/prefs.ts';
	import { claimTimeZone } from '#lib/push/zone.ts';
	import { theme, toasts } from '#lib/stores/index.ts';
	import { TauriTransport, api } from '#lib/transport/index.ts';
	import PairConfirm from '#lib/ui/PairConfirm.svelte';
	import { onMount } from 'svelte';
	import type { CurrentAuthDto } from '@tagmail/api-types';
	import type { LayoutProps } from './$types';

	let { children }: LayoutProps = $props();
	let isDesktop = $state(false);
	let registration = $state<Promise<ServiceWorkerRegistration> | null>(null);
	const syncPushFor = pushSyncer(async () => {
		const r = await registration;
		if (r) await syncPush(r.pushManager, api, pushPrefs);
	});

	function confirmPair() {
		if (desktop.confirmRepair()) void goto('/pair');
	}

	function startPwa() {
		const supported = 'serviceWorker' in navigator;
		if (!shouldRegister({ dev, desktop: false, secure: isSecureContext, supported })) {
			shareRegistration(null);
			return;
		}
		registration = registerServiceWorker(navigator.serviceWorker, {
			onUpdate: (apply) =>
				toasts.show('A new version of Tagmail is available', {
					key: 'pwa-update',
					duration: 0,
					actions: [{ label: 'Reload', run: apply }]
				}),
			onNavigate: (path) => void goto(path)
		});
		registration.catch((error: unknown) =>
			console.warn('service worker registration failed', error)
		);
		shareRegistration(registration);
		api.beforeLogout = () =>
			unsubscribeQuietly(async () => (await registration)?.pushManager ?? null);
	}

	/** The Android app hands `mailto:` links over as `?mailto=`; read once, then drop. */
	function readMailtoParam() {
		const raw = page.url.searchParams.get('mailto');
		if (raw === null) return;
		const mailto = parseMailto(raw);
		if (mailto) composer.open(mailtoDraft(mailto));
		const url = new URL(page.url.href);
		url.searchParams.delete('mailto');
		void replaceState(url, page.state);
	}

	// The router only accepts `replaceState` once the first navigation is done.
	afterNavigate(({ type }) => {
		if (type === 'enter') readMailtoParam();
	});

	let zoneClaimed = false;
	$effect(() => {
		if (zoneClaimed || !page.data.session) return;
		zoneClaimed = true;
		void claimTimeZone(api);
	});

	$effect(() => {
		const auth = page.data.session as CurrentAuthDto | null | undefined;
		const id = auth?.via === 'session' ? auth.session?.id : undefined;
		if (!registration || !id || pushEnv().permission !== 'granted') return;
		void syncPushFor(id);
	});

	onMount(() => {
		theme.init();
		const transport = api.transport;
		isDesktop = transport instanceof TauriTransport;
		if (!(transport instanceof TauriTransport)) {
			startPwa();
			return connectivity.watch(window, () => api.transport.request('/api/version'));
		}
		const stop = desktop.start(api, (event, handler) => transport.listen(event, handler), {
			mailto: (draft) => composer.open(draft),
			pair: () => void goto('/pair')
		});
		return () => void stop.then((unlisten) => unlisten());
	});
</script>

<svelte:head>
	<link rel="icon" href={favicon} />
</svelte:head>

{@render children()}
{#if isDesktop}<PairConfirm onconfirm={confirmPair} />{/if}
