<script lang="ts">
	import { page } from '$app/state';
	import { onDestroy, onMount } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { calendarColor, swatchValue } from '../calendar/views';
	import { bookName } from '../contacts/contacts';
	import {
		accounts,
		buildTree,
		calendars,
		changedText,
		contacts,
		deleteConfirmText,
		deletedText,
		folderJobs,
		hub,
		isInbox,
		labelPath,
		mailboxLabel,
		mergeTarget,
		nav,
		theme,
		toasts,
		unreadOf
	} from '../stores';
	import { LabelJobs } from '../stores/labelJobs.svelte';
	import { version } from '../stores/version.svelte';
	import type { AddressBookDto, CalendarDto, LabelDto } from '@tagmail/api-types';
	import { desktop } from '../desktop/desktop.svelte';
	import { ApiError, api, isDesktop, type MailboxDto } from '../transport';
	import { accountParam, withAccount } from '../views';
	import AccountMarker from './AccountMarker.svelte';
	import { authBadgeLabel, problemShort, syncBadgeLabel } from './accountProblem';
	import { errorText } from './errors';
	import Icon, { type IconName } from './Icon.svelte';
	import TreeItem, { type LabelAction } from './TreeItem.svelte';
	import UnreadCount from './UnreadCount.svelte';

	const inApp = isDesktop();

	let {
		open = false,
		onnavigate,
		onhelp,
		onlogout,
		oncompose
	}: {
		open?: boolean;
		onnavigate: () => void;
		oncompose: () => void;
		onhelp: () => void;
		onlogout: () => void;
	} = $props();

	const STARRED = 'is:starred';
	const SENT = 'in:sent';

	/** The account the open list is scoped to; unified entries are current only without one. */
	const scope = $derived(accountParam(page.url));

	const items: { href: string; label: () => string; icon: IconName; match: () => boolean }[] = [
		{
			href: '/inbox',
			label: () => (accounts.multi ? 'All inboxes' : 'Inbox'),
			icon: 'inbox',
			match: () => page.url.pathname === '/inbox' && scope === null
		},
		{
			href: `/search?q=${encodeURIComponent(STARRED)}`,
			label: () => 'Starred',
			icon: 'star',
			match: () =>
				page.url.pathname === '/search' &&
				page.url.searchParams.get('q') === STARRED &&
				scope === null
		},
		{
			href: `/search?q=${encodeURIComponent(SENT)}`,
			label: () => 'Sent',
			icon: 'send',
			match: () =>
				page.url.pathname === '/search' && page.url.searchParams.get('q') === SENT && scope === null
		}
	];

	/** Collapsed account groups. */
	const collapsed = new SvelteSet<number>();

	/** The global label tree (several accounts; each group has its own folder tree). */
	const labelTree = $derived(buildTree({ mailboxes: [], labels: nav.labels, showHidden: false }));

	function labelTreeOf(account: number) {
		return buildTree({
			mailboxes: [],
			labels: nav.labels.filter((l) => l.accountIds.includes(account)),
			showHidden: false
		});
	}

	let moreOpen = $state(false);

	const currentMailbox = $derived(
		page.url.pathname.startsWith('/mailbox/') ? Number(page.params.id) : null
	);

	function specialIcon(m: MailboxDto): IconName {
		switch (m.role) {
			case 'trash':
				return 'trash';
			case 'junk':
				return 'alert';
			case 'drafts':
				return 'pencil';
			default:
				return 'archive';
		}
	}

	const onCalendar = $derived(page.url.pathname.startsWith('/calendar'));
	const onContacts = $derived(/^\/contacts(\/|$)/.test(page.url.pathname));
	const favoritesShown = $derived(onContacts && page.url.searchParams.get('show') === 'favorites');
	const favoriteCount = $derived(contacts.shown.filter((c) => c.favorite).length);

	function showBook(b: AddressBookDto, visible: boolean) {
		contacts
			.patchBook({ accountId: b.accountId, href: b.href, visible })
			.catch((e: unknown) => toasts.show(errorText(e)));
	}

	function patchCalendar(c: CalendarDto, change: { color?: string; visible?: boolean }) {
		calendars
			.patch({ accountId: c.accountId, href: c.href, ...change })
			.catch((e: unknown) => toasts.show(errorText(e)));
	}

	const currentLabel = $derived(
		page.url.pathname.startsWith('/label/') ? decodeURIComponent(page.params.name ?? '') : null
	);

	/** Rename/delete jobs of labels changed from the tree; followed once the first one starts. */
	const labelJobs = new LabelJobs(api, nav, (text) => toasts.show(text, { tone: 'error' }));
	let stopJobs: (() => void) | null = null;
	onDestroy(() => stopJobs?.());
	onMount(() => void version.load(() => api.version()));

	async function refreshJobs(): Promise<void> {
		if (stopJobs) await labelJobs.load();
		else stopJobs = labelJobs.follow(hub);
	}

	const labelBusy = (key: string) => labelJobs.jobFor(key) !== undefined;

	/** The desktop replica passes folder jobs to the server: not while offline (AC9). */
	const offline = $derived(inApp && desktop.offlineText !== null);

	/** Convert is offered on custom folders of accounts that archive by moving (AC7). */
	function convertible(m: MailboxDto): boolean {
		if (m.role !== null || isInbox(m) || offline) return false;
		return accounts.accounts.find((a) => a.id === m.accountId)?.archiveMode !== 'move_all';
	}

	let converting = $state<MailboxDto | null>(null);
	/** The count the player confirms; a 409 `changed` replaces it with the live one. */
	let convertCount = $state(0);
	let convertChanged = $state(false);
	let labelDraft = $state('');
	let convertError = $state<{ text: string; field: boolean } | null>(null);
	let convertBusy = $state(false);
	let convertDialog = $state<HTMLDialogElement>();
	const merges = $derived(converting ? mergeTarget(labelDraft, nav.labels) : undefined);

	$effect(() => {
		if (!convertDialog) return;
		if (converting && !convertDialog.open) convertDialog.showModal();
		else if (!converting && convertDialog.open) convertDialog.close();
	});

	function startConvert(m: MailboxDto) {
		labelDraft = m.path;
		convertCount = m.messages;
		convertChanged = false;
		convertError = null;
		converting = m;
	}

	async function submitConvert(event: SubmitEvent) {
		event.preventDefault();
		if (!converting || convertBusy) return;
		const folder = converting;
		const path = labelPath(labelDraft);
		if ('error' in path) {
			convertError = { text: path.error, field: true };
			return;
		}
		convertBusy = true;
		convertError = null;
		try {
			const queued = await api.convertMailbox(folder.id, {
				labelName: path.name,
				expectedMessages: convertCount
			});
			folderJobs.queued(queued.jobId, folder.id);
			converting = null;
			toasts.show(`Converting ${folder.path} to the label ${path.name}…`);
		} catch (e) {
			if (e instanceof ApiError && e.code === 'changed' && e.messages !== undefined) {
				convertCount = e.messages;
				convertChanged = true;
			} else {
				convertError = { text: errorText(e), field: e instanceof ApiError && e.status === 422 };
			}
		} finally {
			convertBusy = false;
		}
	}

	let action = $state<{ kind: LabelAction; label: LabelDto } | null>(null);
	let draft = $state('');
	let actionError = $state<string | null>(null);
	let actionBusy = $state(false);
	let actionDialog = $state<HTMLDialogElement>();
	const confirmText = $derived(
		action?.kind === 'delete' ? deleteConfirmText(action.label, nav.labels) : null
	);

	$effect(() => {
		if (!actionDialog) return;
		if (action && !actionDialog.open) actionDialog.showModal();
		else if (!action && actionDialog.open) actionDialog.close();
	});

	function startAction(kind: LabelAction, label: LabelDto) {
		draft = kind === 'rename' ? label.name : '';
		actionError = null;
		action = { kind, label };
	}

	async function submitAction(event: SubmitEvent) {
		event.preventDefault();
		if (!action || actionBusy) return;
		const { kind, label } = action;
		const name = draft.trim();
		if (kind !== 'delete' && !name) {
			actionError = kind === 'add' ? 'Enter a name for the sub-label.' : 'Enter a name.';
			return;
		}
		actionBusy = true;
		actionError = null;
		try {
			if (kind === 'add') {
				const created = await api.createLabel({ name: `${label.name}/${name}` });
				await nav.load();
				toasts.show(`Created label “${created.name}”`);
			} else if (kind === 'rename') {
				if (name !== label.name) {
					await api.updateLabel(label.key, { name });
					await Promise.all([nav.load(), refreshJobs()]);
					toasts.show(`Renamed label “${label.name}” to “${name}”`);
				}
			} else {
				const change = await api.deleteLabel(label.key);
				await Promise.all([nav.load(), refreshJobs()]);
				toasts.show(deletedText(label, change.deleted));
			}
			action = null;
		} catch (e) {
			actionError = errorText(e);
		} finally {
			actionBusy = false;
		}
	}
</script>

<nav
	class="rail"
	class:open
	aria-label={onCalendar ? 'Calendars' : onContacts ? 'Address book' : 'Mailboxes'}
>
	<div class="switch" role="group" aria-label="Mail, calendar or contacts">
		<a
			href="/inbox"
			aria-current={onCalendar || onContacts ? undefined : 'true'}
			title="Mail (g then i)"
			onclick={onnavigate}
		>
			<Icon name="inbox" size={18} />
			<span>Mail</span>
		</a>
		<a href="/calendar" aria-current={onCalendar ? 'true' : undefined} onclick={onnavigate}>
			<Icon name="calendar" size={18} />
			<span>Calendar</span>
		</a>
		<a
			href="/contacts"
			aria-current={onContacts ? 'true' : undefined}
			title="Contacts (g then c)"
			onclick={onnavigate}
		>
			<Icon name="contacts" size={18} />
			<span>Contacts</span>
		</a>
	</div>
	{#if onContacts}
		{#if !contacts.loaded || contacts.writableBooks.length > 0}
			<a class="compose" href="/contacts/new" onclick={onnavigate}>
				<Icon name="personAdd" />
				<span>New contact</span>
			</a>
		{/if}
		<ul class="primary">
			<li>
				<a href="/contacts" aria-current={favoritesShown ? undefined : 'page'} onclick={onnavigate}>
					<Icon name="contacts" />
					<span>All contacts</span>
					{#if contacts.loaded}<span class="tally">{contacts.shown.length}</span>{/if}
				</a>
			</li>
			<li>
				<a
					href="/contacts?show=favorites"
					aria-current={favoritesShown ? 'page' : undefined}
					onclick={onnavigate}
				>
					<Icon name="star" />
					<span>Favorites</span>
					{#if contacts.loaded}<span class="tally">{favoriteCount}</span>{/if}
				</a>
			</li>
		</ul>
		{#if contacts.books.length > 0}
			<h2 class="heading">Address books</h2>
			{#each accounts.accounts.filter((a) => contacts.booksOf(a.id).length > 0) as account (account.id)}
				{#if accounts.multi}<h3 class="account">{account.name}</h3>{/if}
				<ul class="calendars books" aria-label={accounts.multi ? account.name : 'Address books'}>
					{#each contacts.booksOf(account.id) as b (b.href)}
						<li>
							<label title={b.writable ? undefined : 'Read only'}>
								<input
									type="checkbox"
									checked={b.visible}
									onchange={(e) => showBook(b, e.currentTarget.checked)}
								/>
								<span>{bookName(b)}</span>
							</label>
							<span class="tally" aria-label="{contacts.count(b)} contacts">
								{contacts.count(b)}
							</span>
						</li>
					{/each}
				</ul>
			{/each}
		{/if}
	{:else if onCalendar}
		<h2 class="heading">Calendars</h2>
		{#each accounts.accounts.filter((a) => calendars.of(a.id).length > 0) as account (account.id)}
			{#if accounts.multi}<h3 class="account">{account.name}</h3>{/if}
			<ul class="calendars" aria-label={accounts.multi ? account.name : 'Calendars'}>
				{#each calendars.of(account.id) as c (c.href)}
					{@const name = c.displayName ?? c.href}
					<li style:--c={calendarColor(c)}>
						<label>
							<input
								type="checkbox"
								checked={c.visible}
								onchange={(e) => patchCalendar(c, { visible: e.currentTarget.checked })}
							/>
							<span>{name}</span>
						</label>
						<input
							type="color"
							value={swatchValue(c)}
							aria-label="Colour of {name}"
							onchange={(e) => patchCalendar(c, { color: e.currentTarget.value })}
						/>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="none">Calendars of your accounts show up here</p>
		{/each}
	{:else}
		<button class="compose" onclick={oncompose} title="Compose (c)">
			<Icon name="pencil" />
			<span>Compose</span>
		</button>
		<ul class="primary">
			{#each items as item (item.href)}
				<li>
					<a href={item.href} aria-current={item.match() ? 'page' : undefined} onclick={onnavigate}>
						<Icon name={item.icon} />
						<span>{item.label()}</span>
						{#if item.href === '/inbox'}<UnreadCount count={nav.inboxUnread} />{/if}
					</a>
				</li>
			{/each}
			{#if !accounts.multi && nav.specials.length > 0}
				<li>
					<button
						class="more"
						aria-expanded={moreOpen || nav.specials.some((m) => m.id === currentMailbox)}
						aria-controls="nav-more"
						onclick={() => (moreOpen = !moreOpen)}
					>
						<Icon
							name={moreOpen || nav.specials.some((m) => m.id === currentMailbox) ? 'up' : 'down'}
						/>
						<span>More</span>
					</button>
				</li>
			{/if}
		</ul>
		{#if !accounts.multi && (moreOpen || nav.specials.some((m) => m.id === currentMailbox))}
			<ul class="primary" id="nav-more">
				{#each nav.specials as box (box.id)}
					<li>
						<a
							href="/mailbox/{box.id}"
							aria-current={currentMailbox === box.id ? 'page' : undefined}
							onclick={onnavigate}
						>
							<Icon name={specialIcon(box)} />
							<span>{mailboxLabel(box)}</span>
							<UnreadCount count={unreadOf(box)} />
						</a>
					</li>
				{/each}
			</ul>
		{/if}

		<h2 class="heading">Labels</h2>
		{@const tree = accounts.multi ? labelTree : nav.tree}
		{#if tree.length > 0}
			<ul class="tree" aria-label={accounts.multi ? 'Labels' : 'Folders and labels'}>
				{#each tree as node (node.path)}
					<TreeItem
						{node}
						scope={accounts.multi ? 'labels' : 'all'}
						{currentMailbox}
						currentLabel={scope === null ? currentLabel : null}
						{onnavigate}
						onlabelaction={startAction}
						busy={labelBusy}
						onconvert={startConvert}
						{convertible}
						folderBusy={(m) => folderJobs.busy(m)}
					/>
				{/each}
			</ul>
		{:else if nav.loaded}
			<p class="none">{nav.error ? "Labels couldn't load" : 'Labels you add show up here'}</p>
		{/if}

		{#if accounts.multi}
			<h2 class="heading">Accounts</h2>
			{#each accounts.accounts as account (account.id)}
				{@const open = !collapsed.has(account.id)}
				{@const problem = accounts.problems.find((p) => p.id === account.id)?.problem}
				<button
					class="more group"
					aria-expanded={open}
					aria-controls="nav-account-{account.id}"
					onclick={() => (open ? collapsed.add(account.id) : collapsed.delete(account.id))}
				>
					<AccountMarker id={account.id} name={account.name} />
					<span>{account.name}</span>
					{#if problem}
						<span class="warn"><Icon name="alert" size={16} label={problemShort(problem)} /></span>
					{/if}
					<Icon name={open ? 'up' : 'down'} size={16} />
				</button>
				{#if open}
					<ul class="primary nested" id="nav-account-{account.id}" aria-label={account.name}>
						{#each nav.mailboxes.filter((m) => m.accountId === account.id && isInbox(m)) as box (box.id)}
							<li>
								<a
									href={withAccount('/inbox', account.id)}
									aria-current={page.url.pathname === '/inbox' && scope === account.id
										? 'page'
										: undefined}
									onclick={onnavigate}
								>
									<Icon name="inbox" />
									<span>{mailboxLabel(box)}</span>
									<UnreadCount count={box.unread} />
								</a>
							</li>
						{/each}
						{#each nav.treeOf(account.id) as node (node.path)}
							<TreeItem
								{node}
								scope="account:{account.id}"
								indent={28}
								{currentMailbox}
								currentLabel={null}
								{onnavigate}
								onconvert={startConvert}
								{convertible}
								folderBusy={(m) => folderJobs.busy(m)}
							/>
						{/each}
						{#each nav.specials.filter((m) => m.accountId === account.id) as box (box.id)}
							<li>
								<a
									href="/mailbox/{box.id}"
									aria-current={currentMailbox === box.id ? 'page' : undefined}
									onclick={onnavigate}
								>
									<Icon name={specialIcon(box)} />
									<span>{mailboxLabel(box)}</span>
									<UnreadCount count={unreadOf(box)} />
								</a>
							</li>
						{/each}
						{#each labelTreeOf(account.id) as node (node.path)}
							<TreeItem
								{node}
								scope="account-labels:{account.id}"
								indent={28}
								account={account.id}
								{currentMailbox}
								currentLabel={scope === account.id ? currentLabel : null}
								{onnavigate}
							/>
						{/each}
					</ul>
				{/if}
			{/each}
		{/if}
	{/if}

	<div class="grow"></div>
	<ul class="footer">
		<!-- On every page and with a single account too: the one way to notice sync stopped. -->
		{#each accounts.problems as { id, problem } (id)}
			{@const name = accounts.name(id)}
			{@const auth = problem === 'auth_failed'}
			<li>
				<a
					class="attention"
					href="/settings/accounts/{id}"
					aria-label={auth ? authBadgeLabel(name) : syncBadgeLabel(name)}
					title={auth
						? `Sign-in to ${name} failed; open its settings to fix it`
						: `Syncing ${name} keeps failing; open its settings for details`}
					aria-current={page.url.pathname === `/settings/accounts/${id}` ? 'page' : undefined}
					onclick={onnavigate}
				>
					<Icon name="alert" />
					<span>
						{accounts.multi
							? `${name}: ${problemShort(problem).toLowerCase()}`
							: problemShort(problem)}
					</span>
				</a>
			</li>
		{/each}
		<li>
			<a
				href="/settings/accounts"
				aria-current={page.url.pathname.startsWith('/settings/accounts') ? 'page' : undefined}
				onclick={onnavigate}
			>
				<Icon name="account" />
				<span>Accounts</span>
			</a>
		</li>
		<li>
			<a
				href="/settings/labels"
				aria-current={page.url.pathname === '/settings/labels' ? 'page' : undefined}
				onclick={onnavigate}
			>
				<Icon name="tag" />
				<span>Labels & folders</span>
			</a>
		</li>
		<li>
			{#if inApp}
				<a
					href="/settings/desktop"
					aria-current={page.url.pathname === '/settings/desktop' ? 'page' : undefined}
					onclick={onnavigate}
				>
					<Icon name="devices" />
					<span>This device</span>
				</a>
			{:else}
				<a
					href="/settings/devices"
					aria-current={page.url.pathname === '/settings/devices' ? 'page' : undefined}
					onclick={onnavigate}
				>
					<Icon name="devices" />
					<span>Devices &amp; sessions</span>
				</a>
			{/if}
		</li>
		<li class="tools">
			<button onclick={() => theme.cycle()} aria-label="Switch light or dark theme" title="Theme">
				<Icon name={theme.choice === 'dark' ? 'sun' : 'moon'} size={18} />
			</button>
			<button onclick={onhelp} aria-label="Keyboard shortcuts" title="Keyboard shortcuts (?)">
				<Icon name="keyboard" size={18} />
			</button>
			{#if !inApp}
				<a
					href="/settings/notifications"
					aria-label="Notifications"
					title="Notifications"
					aria-current={page.url.pathname === '/settings/notifications' ? 'page' : undefined}
					onclick={onnavigate}
				>
					<Icon name="bell" size={18} />
				</a>
				<button onclick={onlogout} aria-label="Sign out" title="Sign out">
					<Icon name="logout" size={18} />
				</button>
			{/if}
		</li>
	</ul>
	{#if inApp}
		{#if desktop.status}
			<p class="version" data-version="desktop">
				v{desktop.status.clientVersion}{desktop.status.serverVersion
					? ` · server v${desktop.status.serverVersion}`
					: ''}
			</p>
		{/if}
	{:else if version.info}
		<p
			class="version"
			title="Server v{version.info.server}, API {version.info.api.major}.{version.info.api.minor}"
		>
			v{version.info.server}
		</p>
	{/if}

	<dialog
		bind:this={actionDialog}
		class="label-action"
		aria-labelledby="label-action-title"
		onclose={() => (action = null)}
	>
		{#if action}
			<form onsubmit={submitAction}>
				{#if confirmText}
					<h2 id="label-action-title">{confirmText.question}</h2>
					<p>{confirmText.detail}</p>
				{:else}
					<h2 id="label-action-title">
						{action.kind === 'add'
							? `New label under ${action.label.name}`
							: `Rename label ${action.label.name}`}
					</h2>
					<label class="field">
						<span>{action.kind === 'add' ? 'Sub-label name' : 'New name'}</span>
						<!-- svelte-ignore a11y_autofocus -->
						<input bind:value={draft} maxlength="200" spellcheck="false" autofocus />
					</label>
				{/if}
				{#if actionError}<p class="error" role="alert">{actionError}</p>{/if}
				<div class="actions">
					<button class="btn" type="button" onclick={() => (action = null)}>Cancel</button>
					<button
						class="btn {action.kind === 'delete' ? 'danger' : 'primary'}"
						type="submit"
						disabled={actionBusy}
					>
						{action.kind === 'delete' ? 'Delete' : action.kind === 'add' ? 'Create' : 'Rename'}
					</button>
				</div>
			</form>
		{/if}
	</dialog>

	<dialog
		bind:this={convertDialog}
		class="label-action"
		aria-labelledby="convert-title"
		onclose={() => (converting = null)}
	>
		{#if converting}
			<form onsubmit={submitConvert} novalidate>
				<h2 id="convert-title">Convert {converting.path} to a label</h2>
				<label class="field">
					<span>Label name</span>
					<!-- svelte-ignore a11y_autofocus -->
					<input
						bind:value={labelDraft}
						maxlength="200"
						spellcheck="false"
						autofocus
						aria-invalid={convertError?.field || undefined}
						aria-describedby={convertError?.field ? 'convert-error' : undefined}
					/>
				</label>
				{#if convertError?.field}
					<p class="error" id="convert-error" role="alert">{convertError.text}</p>
				{/if}
				{#if convertChanged}
					<p class="error" role="alert">{changedText(convertCount)}</p>
				{/if}
				<p class="count">
					{convertCount === 1 ? '1 message gets' : `${convertCount} messages get`} the label and move
					to Archive, then the folder is deleted.
				</p>
				{#if merges}
					<p class="merge" role="status">This merges into existing label “{merges.name}”.</p>
				{/if}
				<p class="help">
					Messages flagged \Deleted move to Archive still flagged. Horde and Thunderbird show the
					label as a keyword (tag). If mail arrives in the folder while it is converted, the folder
					and that mail are kept. Right before the delete the folder is renamed for a moment; mail
					filed into it then goes where your server puts mail for a missing folder, usually the
					inbox.
				</p>
				{#if convertError && !convertError.field}
					<p class="error" role="alert">{convertError.text}</p>
				{/if}
				<div class="actions">
					<button class="btn" type="button" onclick={() => (converting = null)}>Cancel</button>
					<button class="btn primary" type="submit" disabled={convertBusy}>Convert</button>
				</div>
			</form>
		{/if}
	</dialog>
</nav>

<style>
	.rail {
		display: flex;
		flex-direction: column;
		height: 100%;
		padding: 4px 12px 12px 8px;
		overflow-y: auto;
	}

	.rail > * {
		flex-shrink: 0;
	}

	.compose {
		display: inline-flex;
		align-items: center;
		gap: 12px;
		align-self: flex-start;
		height: 52px;
		margin: 0 0 14px 4px;
		padding: 0 22px 0 18px;
		border: 0;
		border-radius: 16px;
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 650;
		font-size: 14.5px;
		cursor: pointer;
		transition:
			box-shadow 140ms var(--ease),
			transform 140ms var(--ease);
	}

	.compose:hover {
		box-shadow: var(--shadow);
	}

	a.compose:hover {
		background: var(--accent-soft);
	}

	.tally {
		margin-left: auto;
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 12px;
		font-weight: 500;
	}

	.compose:active {
		transform: translateY(1px);
	}

	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	a,
	.more {
		display: flex;
		align-items: center;
		gap: 14px;
		height: 34px;
		padding: 0 14px 0 16px;
		border-radius: 0 999px 999px 0;
		color: var(--ink-2);
		text-decoration: none;
		font-weight: 520;
	}

	a span,
	.more span {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.more {
		width: 100%;
		border: 0;
		background: none;
		cursor: pointer;
	}

	a:hover,
	.more:hover {
		background: var(--hover);
	}

	a[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 680;
	}

	.heading {
		margin: 18px 0 6px 16px;
		color: var(--muted);
		font-size: 11px;
		font-weight: 650;
		letter-spacing: 0.09em;
		text-transform: uppercase;
	}

	.grow {
		flex: 1;
	}

	.switch {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 2px;
		margin: 0 0 14px 4px;
		padding: 3px;
		border-radius: 12px;
		background: color-mix(in oklab, var(--ink) 7%, transparent);
	}

	.switch a {
		flex-direction: column;
		justify-content: center;
		gap: 2px;
		height: 46px;
		padding: 0 4px;
		border-radius: 9px;
		font-size: 12px;
	}

	.switch a[aria-current='true'] {
		background: var(--surface);
		color: var(--ink);
		box-shadow: var(--shadow);
		font-weight: 650;
	}

	.account {
		margin: 10px 0 2px 16px;
		color: var(--ink-2);
		font-size: 13px;
		font-weight: 600;
	}

	.calendars li {
		display: flex;
		align-items: center;
		gap: 6px;
		padding-right: 6px;
		border-radius: 0 999px 999px 0;
	}

	.calendars li:hover {
		background: var(--hover);
	}

	.calendars label {
		display: flex;
		flex: 1;
		align-items: center;
		gap: 12px;
		min-width: 0;
		height: 34px;
		padding-left: 16px;
		color: var(--ink-2);
		font-weight: 520;
		cursor: pointer;
	}

	.calendars label span {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.books li {
		--c: var(--accent);
		padding-right: 14px;
	}

	.calendars input[type='checkbox'] {
		width: 18px;
		height: 18px;
		margin: 0 2px 0 0;
		accent-color: var(--c);
	}

	.calendars input[type='color'] {
		flex: none;
		width: 22px;
		height: 22px;
		padding: 0;
		border: 1px solid var(--line-strong);
		border-radius: 50%;
		background: none;
		cursor: pointer;
	}

	.calendars input[type='color']::-webkit-color-swatch-wrapper {
		padding: 2px;
	}

	.calendars input[type='color']::-webkit-color-swatch {
		border: 0;
		border-radius: 50%;
	}

	.calendars input[type='color']::-moz-color-swatch {
		border: 0;
		border-radius: 50%;
	}

	.group {
		margin-top: 2px;
		font-weight: 600;
	}

	.group span {
		flex: 1;
		text-align: left;
	}

	.group .warn {
		flex: none;
		color: var(--danger);
	}

	.attention {
		color: var(--danger);
		font-weight: 600;
	}

	.attention:hover,
	.attention[aria-current='page'] {
		background: var(--danger-soft);
		color: var(--danger);
	}

	.nested a {
		padding-left: 28px;
	}

	dialog {
		width: min(460px, calc(100vw - 32px));
		padding: 20px 24px;
		border: 1px solid var(--line);
		border-radius: var(--radius-lg);
		background: var(--surface-raised);
		color: var(--ink);
		box-shadow: var(--shadow-lg);
	}

	dialog::backdrop {
		background: rgb(8 10 14 / 0.45);
	}

	@media (prefers-color-scheme: dark) {
		dialog::backdrop {
			background: rgb(0 0 0 / 0.7);
		}
	}

	dialog h2 {
		margin: 0 0 8px;
		font-size: 18px;
		font-weight: 650;
		overflow-wrap: anywhere;
	}

	dialog p {
		margin: 0 0 12px;
		overflow-wrap: anywhere;
	}

	.field {
		display: grid;
		gap: 5px;
		color: var(--muted);
		font-size: 13px;
	}

	.field input {
		height: 36px;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
		font-size: 14px;
	}

	dialog .error {
		margin: 12px 0 0;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
		font-size: 13px;
	}

	dialog .count {
		margin-top: 14px;
	}

	dialog :is(.help, .merge) {
		color: var(--muted);
		font-size: 13px;
	}

	dialog .merge {
		color: var(--accent);
	}

	dialog .actions {
		display: flex;
		justify-content: flex-end;
		gap: 10px;
		margin-top: 16px;
	}

	.none {
		margin: 4px 16px;
		color: var(--faint);
		font-size: 13px;
	}

	.version {
		margin: 8px 0 0 10px;
		color: var(--faint);
		font-size: 12px;
	}

	.footer {
		margin-top: 16px;
		padding-top: 10px;
		border-top: 1px solid var(--line);
	}

	.tools {
		display: flex;
		gap: 4px;
		padding: 8px 0 0 10px;
	}

	.tools :is(button, a) {
		display: grid;
		place-items: center;
		padding: 0;
		width: 36px;
		height: 36px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: var(--muted);
		cursor: pointer;
	}

	.tools :is(button, a):hover {
		background: var(--hover);
		color: var(--ink);
	}

	.tools a[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
	}

	@media (pointer: coarse), (max-width: 720px) {
		a,
		.more,
		.calendars label {
			height: 44px;
		}

		.switch a {
			height: 50px;
		}

		.tools :is(button, a) {
			width: 44px;
			height: 44px;
		}
	}
</style>
