<script lang="ts">
	import { afterNavigate, goto, invalidateAll } from '$app/navigation';
	import { page } from '$app/state';
	import { shortcuts } from '#lib/shortcuts/index.ts';
	import ComposeDock from '#lib/compose/ComposeDock.svelte';
	import { composer, outbox } from '#lib/compose/composer.svelte.ts';
	import {
		accounts,
		currentAccount,
		folderJobs,
		folderJobText,
		folderSettings,
		hub,
		lists,
		nav,
		ops,
		prefs,
		resetAppState,
		toasts
	} from '#lib/stores/index.ts';
	import { findByName } from '#lib/ops/labels.ts';
	import type { FolderJobDto } from '@tagmail/api-types';
	import { api } from '#lib/transport/index.ts';
	import DesktopBanners from '#lib/ui/DesktopBanners.svelte';
	import HelpOverlay from '#lib/ui/HelpOverlay.svelte';
	import Icon from '#lib/ui/Icon.svelte';
	import LabelJump from '#lib/ui/LabelJump.svelte';
	import LabelPicker from '#lib/ui/LabelPicker.svelte';
	import MovePicker from '#lib/ui/MovePicker.svelte';
	import Toaster from '#lib/ui/Toaster.svelte';
	import UnsyncedPanel from '#lib/ui/UnsyncedPanel.svelte';
	import Logo from '#lib/ui/Logo.svelte';
	import NavRail from '#lib/ui/NavRail.svelte';
	import QuickSettings from '#lib/ui/QuickSettings.svelte';
	import { navigate } from '#lib/ui/navigate.ts';
	import OfflineBanner from '#lib/pwa/OfflineBanner.svelte';
	import { connectivity } from '#lib/pwa/connectivity.svelte.ts';
	import { withAccount } from '#lib/views.ts';
	import { NAV_WIDTH_DEFAULT, NAV_WIDTH_MAX, NAV_WIDTH_MIN, clampNavWidth } from '#lib/prefs.ts';
	import SearchBar from '#lib/ui/SearchBar.svelte';
	import { appIndexNow, setAppIndex } from '#lib/ui/appHistory.ts';
	import { headerSearch, scopeOf } from '#lib/ui/headerSearch.svelte.ts';
	import { selectionBar } from '#lib/ui/selectionBar.svelte.ts';
	import { onMount, tick } from 'svelte';
	import type { LayoutProps } from './$types';

	let { children }: LayoutProps = $props();

	let search: SearchBar | undefined = $state();
	let helpOpen = $state(false);
	let labelJumpOpen = $state(false);
	let drawerOpen = $state(false);
	let compact = $state(false);
	let menuButton: HTMLButtonElement | undefined = $state();
	let navEl: HTMLDivElement | undefined = $state();
	let entered = false;

	const PHONE_QUERY = '(max-width: 720px)';
	const NAV_STEP = 8;
	/** The width while the handle is dragged; stored on release. */
	let dragWidth: number | null = $state(null);
	let dragFrom = { x: 0, width: 0 };
	const navWidth = $derived(dragWidth ?? prefs.navWidth);

	function resizeStart(e: PointerEvent) {
		if (e.button !== 0) return;
		e.preventDefault();
		(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		dragFrom = { x: e.clientX, width: prefs.navWidth };
		dragWidth = prefs.navWidth;
	}

	function resizeMove(e: PointerEvent) {
		if (dragWidth === null) return;
		dragWidth = clampNavWidth(dragFrom.width + e.clientX - dragFrom.x);
	}

	function resizeEnd() {
		if (dragWidth === null) return;
		prefs.setNavWidth(dragWidth);
		dragWidth = null;
	}

	function resizeKey(e: KeyboardEvent) {
		const step = { ArrowLeft: -NAV_STEP, ArrowRight: NAV_STEP }[e.key];
		if (step === undefined) return;
		e.preventDefault();
		e.stopPropagation();
		prefs.setNavWidth(prefs.navWidth + step);
	}
	const onThread = $derived(page.url.pathname.startsWith('/thread/'));
	const scope = $derived(scopeOf(page.url.pathname));
	const onMailList = $derived(!onThread && scope === 'mail');
	/** One conversation or contact: on phones it brings its own Back and fills the screen. */
	const single = $derived(onThread || /^\/contacts\/./.test(page.url.pathname));
	const bare = $derived(compact && single);
	let unsyncedOpen = $state(false);

	/** A change still on its way after this long gets surfaced; quick ones never flash. */
	const STALE_MS = 3000;
	let now = $state(Date.now());

	const unsyncedFailed = $derived(ops.failedCount + outbox.failed.length);
	const unsynced = $derived(
		ops.unsynced.filter((o) => o.status === 'failed' || now - o.createdAt > STALE_MS).length +
			outbox.failed.length
	);

	$effect(() => {
		if (ops.unsynced.length === 0) return;
		const timer = setInterval(() => (now = Date.now()), 1000);
		return () => clearInterval(timer);
	});

	const query = $derived(
		page.url.pathname === '/search' ? (page.url.searchParams.get('q') ?? '') : ''
	);

	/*
	 * Each history entry keeps its own `appIndex` (see appHistory.ts):
	 * popstate and replacing navigations (which carry `page.state` over)
	 * restore it, and one to the same URL keeps it, rather than count.
	 */
	afterNavigate((navigation) => {
		const pushed = entered && navigation.type !== 'popstate';
		entered = true;
		const kept = page.state.appIndex;
		if (kept !== undefined) {
			setAppIndex(kept);
			return;
		}
		const reloaded = navigation.from?.url.href === navigation.to?.url.href;
		let appIndex = appIndexNow();
		if (!reloaded) appIndex = pushed ? appIndex + 1 : 0;
		setAppIndex(appIndex);
		void goto(page.url.href, { shallow: true, replace: true, state: { ...page.state, appIndex } });
	});

	// A filter typed for one section doesn't follow into the next.
	$effect(() => {
		void scope;
		return () => headerSearch.reset();
	});

	function openDrawer() {
		drawerOpen = true;
		requestAnimationFrame(() => navEl?.querySelector<HTMLElement>('a, button')?.focus());
	}

	async function closeDrawer() {
		drawerOpen = false;
		await tick();
		menuButton?.focus();
	}

	/** Keeps Tab inside the open drawer; the rest of the page is inert behind it. */
	function trapTab(e: KeyboardEvent) {
		if (!navEl) return;
		const focusable = [...navEl.querySelectorAll<HTMLElement>('a[href], button:not(:disabled)')];
		if (focusable.length === 0) return;
		const first = focusable[0];
		const last = focusable[focusable.length - 1];
		const inside = navEl.contains(document.activeElement);
		if (e.shiftKey && (!inside || document.activeElement === first)) last.focus();
		else if (!e.shiftKey && (!inside || document.activeElement === last)) first.focus();
		else return;
		e.preventDefault();
	}

	onMount(() => {
		const mq = matchMedia(PHONE_QUERY);
		compact = mq.matches;
		prefs.phone = mq.matches;
		const onChange = () => {
			compact = mq.matches;
			prefs.phone = mq.matches;
			drawerOpen = false;
		};
		mq.addEventListener('change', onChange);
		api.onUnauthorized = (error) => {
			resetAppState();
			const next = encodeURIComponent(location.pathname + location.search);
			if (error.code === 'unpaired') void goto('/pair');
			else void goto(error.code === 'setup_required' ? '/setup' : `/login?next=${next}`);
		};
		void nav.load();
		void accounts.load();
		// Sign-in failures show in the nav on every page, not only in account settings.
		const stopStatus = accounts.poll();
		void folderSettings.load();
		folderJobs.follow(hub);
		const stopFolderJobs = folderJobs.onFinish((job, id) => void folderJobFinished(job, id));
		// Outbox and op events matter on every page, not only once a list loaded.
		if (!hub.running) hub.start(undefined);
		void ops.load().catch(() => undefined);
		void outbox.load().catch(() => undefined);
		void composer.loadIdentities().catch(() => undefined);
		const pop = shortcuts.push((action) => {
			switch (action) {
				case 'compose':
					composer.open();
					return true;
				case 'search':
					// On phones a hidden header has no field to focus.
					if (!search || bare || (compact && selectionBar.active)) return false;
					search.focus();
					return true;
				case 'help':
					helpOpen = !helpOpen;
					return true;
				case 'goInbox':
					void goto(withAccount('/inbox', currentAccount(page.url)));
					return true;
				case 'goLabel':
					labelJumpOpen = true;
					return true;
				case 'goContacts':
					void goto('/contacts');
					return true;
				case 'back':
					if (page.url.pathname.startsWith('/thread/')) {
						void navigate(lists.currentPath);
						return true;
					}
					return false;
				case 'escape':
					if (
						document.activeElement instanceof HTMLElement &&
						document.activeElement !== document.body
					) {
						document.activeElement.blur();
						return true;
					}
					return false;
				default:
					return false;
			}
		});
		const stopRecovery = connectivity.onRecovered(() => {
			void invalidateAll();
			void nav.load();
			void accounts.load();
			void folderSettings.load();
			for (const list of lists.all()) void list.load();
		});
		return () => {
			mq.removeEventListener('change', onChange);
			stopStatus();
			stopFolderJobs();
			pop();
			stopRecovery();
		};
	});

	/**
	 * A folder job ended (AC9): the open view of a deleted or converted
	 * folder moves to the inbox or to the new label instead of failing.
	 */
	async function folderJobFinished(job: FolderJobDto, mailboxId: number | null) {
		const text = folderJobText(job);
		if (job.phase !== 'done') {
			toasts.show(text, { tone: 'error', key: `folder-job-${job.id}` });
			return;
		}
		const open = mailboxId !== null && page.url.pathname === `/mailbox/${mailboxId}`;
		if (!open) {
			toasts.show(text, { key: `folder-job-${job.id}` });
			return;
		}
		let target = withAccount('/inbox', accounts.multi ? job.accountId : null);
		if (job.kind === 'convert' && job.labelName) {
			await nav.load();
			const label = findByName(nav.labels, job.labelName);
			if (label) target = `/label/${encodeURIComponent(label.key)}`;
		}
		await goto(target, { replaceState: true });
		toasts.show(
			job.kind === 'delete'
				? `Folder ${job.path} was deleted`
				: `Folder ${job.path} is now the label ${job.labelName ?? job.path}`,
			{ key: `folder-job-${job.id}` }
		);
	}

	async function logout() {
		try {
			await api.logout();
		} finally {
			resetAppState();
			await goto('/login');
		}
	}
</script>

<svelte:window
	onkeydowncapture={(e) => {
		if (!drawerOpen) return;
		if (e.key === 'Tab') trapTab(e);
		if (e.key !== 'Escape') return;
		e.preventDefault();
		void closeDrawer();
	}}
/>

<a class="skip" href="#main">Skip to conversations</a>
<div
	class="shell"
	class:drawer={drawerOpen}
	class:selecting={selectionBar.active}
	class:bare
	style:--nav-w="{navWidth}px"
>
	<!-- On phones the list's selection bar, or a conversation's or contact's own bar, takes the header's place. -->
	<header class="top" inert={compact && drawerOpen} hidden={selectionBar.active || bare}>
		<!-- On phones the nav's sign-in warning hides in the drawer; the dot points there. -->
		<button
			class="menu"
			class:attention={accounts.problems.length > 0}
			aria-label={accounts.authFailed.length > 0
				? 'Menu (sign-in failed)'
				: accounts.problems.length > 0
					? 'Menu (sync keeps failing)'
					: 'Menu'}
			aria-expanded={drawerOpen}
			aria-controls="nav"
			bind:this={menuButton}
			onclick={() => (drawerOpen ? void closeDrawer() : openDrawer())}
		>
			<Icon name="menu" />
		</button>
		<div class="brand"><Logo /></div>
		<SearchBar bind:this={search} {query} {scope} />
		{#if unsynced > 0}
			<button
				class="unsynced"
				class:failed={unsyncedFailed > 0}
				onclick={() => (unsyncedOpen = true)}
				aria-haspopup="dialog"
			>
				<Icon name={unsyncedFailed > 0 ? 'alert' : 'sync'} size={16} />
				<span>{unsynced} unsynced</span>
			</button>
		{/if}
		<QuickSettings />
	</header>
	<div
		class="side"
		id="nav"
		bind:this={navEl}
		inert={compact && !drawerOpen}
		role={compact ? 'dialog' : undefined}
		aria-modal={compact && drawerOpen ? 'true' : undefined}
		aria-label={compact ? 'Menu' : undefined}
	>
		<NavRail
			open={drawerOpen}
			onnavigate={() => (drawerOpen = false)}
			oncompose={() => {
				drawerOpen = false;
				composer.open();
			}}
			onhelp={() => (helpOpen = true)}
			onlogout={logout}
		/>
		<!-- A focusable separator is a widget (WAI-ARIA window splitter); Svelte lists it as static. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
		<div
			class="resize"
			role="separator"
			aria-label="Resize navigation"
			aria-orientation="vertical"
			aria-controls="nav"
			aria-valuenow={navWidth}
			aria-valuemin={NAV_WIDTH_MIN}
			aria-valuemax={NAV_WIDTH_MAX}
			aria-valuetext="{navWidth} pixels"
			tabindex="0"
			title="Drag to resize, double-click to reset"
			onpointerdown={resizeStart}
			onpointermove={resizeMove}
			onpointerup={resizeEnd}
			onpointercancel={resizeEnd}
			onkeydown={resizeKey}
			ondblclick={() => prefs.setNavWidth(NAV_WIDTH_DEFAULT)}
		></div>
	</div>
	<button class="scrim" tabindex="-1" aria-label="Close menu" onclick={() => void closeDrawer()}
	></button>
	<main id="main" inert={compact && drawerOpen}>
		<DesktopBanners />
		<OfflineBanner />
		{#if accounts.notices.length > 0}
			<ul class="banners">
				{#each accounts.notices as notice (`${notice.accountId}:${notice.code}`)}
					<li role="status" data-notice={notice.code}>
						<Icon name="alert" size={16} />
						<span>
							{#if notice.code === 'labels_degraded'}
								<strong>{notice.name}</strong> drops labels it doesn't know, so some labels may not stick
								there.
							{:else}
								<strong>{notice.name}</strong> has no address to send from yet.
							{/if}
						</span>
						<a href="/settings/accounts/{notice.accountId}">Account settings</a>
					</li>
				{/each}
			</ul>
		{/if}
		{@render children()}
	</main>
	{#if compact && onMailList && !drawerOpen && !selectionBar.active}
		<button class="fab" inert={drawerOpen} onclick={() => composer.open()} title="Compose">
			<Icon name="pencil" size={22} />
			<span>Compose</span>
		</button>
	{/if}
</div>

<HelpOverlay bind:open={helpOpen} />
<LabelJump bind:open={labelJumpOpen} />
<LabelPicker />
<MovePicker />
<UnsyncedPanel bind:open={unsyncedOpen} />
<ComposeDock />
<Toaster />

<style>
	.skip {
		position: absolute;
		left: 12px;
		top: -60px;
		z-index: 100;
		padding: 8px 14px;
		border-radius: 8px;
		background: var(--accent);
		color: var(--accent-ink);
	}

	.skip:focus {
		top: 10px;
	}

	.shell {
		display: grid;
		grid-template-columns: var(--nav-w) minmax(0, 1fr);
		grid-template-rows: var(--topbar-h) minmax(0, 1fr);
		height: 100dvh;
	}

	.top {
		grid-column: 1 / -1;
		display: flex;
		align-items: center;
		gap: 16px;
		padding: 0 20px 0 12px;
	}

	.brand {
		width: calc(var(--nav-w) - 28px);
		padding-left: 12px;
	}

	.menu {
		display: none;
		flex: none;
		place-items: center;
		width: 44px;
		height: 44px;
		border: 0;
		border-radius: 50%;
		background: none;
		cursor: pointer;
	}

	.menu:hover {
		background: var(--hover);
	}

	.menu.attention {
		position: relative;
	}

	.menu.attention::after {
		content: '';
		position: absolute;
		top: 9px;
		right: 9px;
		width: 9px;
		height: 9px;
		border: 2px solid var(--surface);
		border-radius: 50%;
		background: var(--danger);
	}

	.unsynced {
		display: inline-flex;
		flex: none;
		align-items: center;
		gap: 6px;
		height: 32px;
		margin-left: auto;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 999px;
		background: var(--surface);
		color: var(--ink-2);
		font-size: 12.5px;
		font-weight: 600;
		cursor: pointer;
	}

	.unsynced.failed {
		border-color: color-mix(in oklab, var(--danger) 50%, transparent);
		background: var(--danger-soft);
		color: var(--danger);
	}

	.top > :global([data-quick-settings]) {
		margin-left: auto;
	}

	.unsynced + :global([data-quick-settings]) {
		margin-left: 0;
	}

	.side {
		position: relative;
		min-height: 0;
	}

	/* z-index: main's children are layers (will-change), which would cover the handle. */
	.resize {
		position: absolute;
		inset-block: 0;
		inset-inline-end: -4px;
		z-index: 1;
		width: 8px;
		cursor: col-resize;
		touch-action: none;
	}

	.resize:hover,
	.resize:focus-visible {
		outline: none;
		background: linear-gradient(var(--accent), var(--accent)) center / 2px 100% no-repeat;
	}

	.scrim {
		display: none;
	}

	.fab {
		position: fixed;
		right: calc(16px + env(safe-area-inset-right));
		bottom: calc(16px + env(safe-area-inset-bottom));
		z-index: 20;
		display: inline-flex;
		align-items: center;
		gap: 12px;
		height: 56px;
		padding: 0 20px 0 18px;
		border: 0;
		border-radius: 16px;
		background: var(--accent-soft);
		color: var(--accent);
		box-shadow: var(--shadow);
		font-size: 15px;
		font-weight: 650;
		cursor: pointer;
	}

	.fab:active {
		transform: translateY(1px);
	}

	main {
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
		margin: 0 16px 16px 0;
		overflow: hidden;
		border-radius: var(--radius-lg);
		border: 1px solid var(--line);
		background: var(--surface);
	}

	/* A blurred shadow on main cost WebKit ~100 ms per startup frame and was
	   repainted on every scroll frame; the border and this layer avoid both. */
	main > :global(*) {
		flex: 1;
		min-height: 0;
		will-change: transform;
	}

	main > .banners {
		flex: none;
		margin: 0;
		padding: 0;
		list-style: none;
		will-change: auto;
	}

	.banners li {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 9px 16px;
		border-bottom: 1px solid color-mix(in oklab, var(--danger) 30%, transparent);
		background: color-mix(in oklab, var(--danger) 12%, var(--surface));
		color: var(--ink);
		font-size: 13px;
	}

	.banners span {
		flex: 1;
	}

	.banners a {
		flex: none;
		color: var(--accent);
		font-weight: 600;
	}

	@media (pointer: coarse), (max-width: 720px) {
		.unsynced {
			height: 44px;
		}
	}

	@media (max-width: 720px) {
		.shell {
			grid-template-columns: minmax(0, 1fr);
			/* 8px above and below the 48px bar, so the page never touches it. */
			grid-template-rows: calc(64px + env(safe-area-inset-top)) minmax(0, 1fr);
			padding: 0 env(safe-area-inset-right) 0 env(safe-area-inset-left);
		}

		.selecting,
		.bare {
			grid-template-rows: minmax(0, 1fr);
		}

		/* Without the header, the page's own bar clears the notch. */
		.bare main {
			padding-top: env(safe-area-inset-top);
		}

		.top[hidden] {
			display: none;
		}

		/* Gmail's phone header: one rounded bar holding menu, search and settings. */
		.top {
			gap: 4px;
			position: relative;
			margin: calc(8px + env(safe-area-inset-top)) 12px 0;
			height: 48px;
			padding: 0 4px;
			border-radius: 28px;
			background: var(--surface);
			box-shadow: 0 1px 3px rgb(20 23 28 / 0.12);
		}

		.brand {
			display: none;
		}

		.resize {
			display: none;
		}

		.menu {
			display: grid;
		}

		.side {
			position: fixed;
			inset: 0 auto 0 0;
			z-index: 50;
			width: min(300px, 84vw);
			padding: calc(12px + env(safe-area-inset-top)) 0 env(safe-area-inset-bottom)
				env(safe-area-inset-left);
			background: var(--bg);
			box-shadow: var(--shadow-lg);
			transform: translateX(-102%);
			transition: transform 200ms var(--ease);
		}

		.drawer .side {
			transform: none;
		}

		.drawer .scrim {
			display: block;
			position: fixed;
			inset: 0;
			z-index: 40;
			border: 0;
			background: rgb(8 10 14 / 0.4);
		}

		main {
			margin: 0;
			padding-bottom: env(safe-area-inset-bottom);
			border: 0;
			border-radius: 0;
		}
	}
</style>
