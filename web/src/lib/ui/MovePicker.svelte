<script lang="ts">
	import { pickers, runOp } from '../ops/actions.svelte';
	import { accounts, isInbox, mailboxLabel, nav } from '../stores';
	import { treeRows, type PickerRow } from '../stores/tree';
	import type { MailboxDto } from '../transport';
	import Icon, { type IconName } from './Icon.svelte';

	let dialog: HTMLDialogElement;
	let input: HTMLInputElement | undefined = $state();
	let filter = $state('');
	let active = $state(0);

	const target = $derived(pickers.move);
	const current = $derived(
		target?.view?.startsWith('mailbox:') ? Number(target.view.slice('mailbox:'.length)) : null
	);
	/** Accounts of the threads being moved; folders of other accounts can't take them. */
	const targetAccounts = $derived(new Set(target?.rows.map((r) => r.accountId)));
	/**
	 * Per account: its system mailboxes, then its folders as an indented tree
	 * by path (`nav.treeOf` leaves hidden ones out unless they are shown). A
	 * filter lists the matches flat, by their whole path.
	 */
	const rows = $derived.by((): PickerRow<MailboxDto>[] => {
		const f = filter.trim().toLowerCase();
		const allowed = (m: MailboxDto) =>
			m.id !== current && (targetAccounts.size === 0 || targetAccounts.has(m.accountId));
		const system = nav.mailboxes.filter((m) => (isInbox(m) || m.role !== null) && allowed(m));
		const flat = (m: MailboxDto): PickerRow<MailboxDto> => ({
			key: `${m.accountId}:#${m.id}`,
			text: mailboxLabel(m),
			path: mailboxLabel(m),
			depth: 0,
			item: m
		});
		if (f) {
			return accounts
				.inOrder([...system, ...nav.folders.filter(allowed)])
				.filter((m) => mailboxLabel(m).toLowerCase().includes(f))
				.map(flat);
		}
		const ids = accounts
			.inOrder(nav.mailboxes)
			.map((m) => m.accountId)
			.filter((a) => targetAccounts.size === 0 || targetAccounts.has(a));
		return [...new Set(ids)].flatMap((account) => [
			...system.filter((m) => m.accountId === account).map(flat),
			...treeRows(
				nav.treeOf(account),
				(n) => (n.folder && allowed(n.folder) ? n.folder : null),
				`${account}:`
			)
		]);
	});
	/** The rows a move can go to, in list order; `active` indexes these. */
	const options = $derived(rows.filter((r) => r.item !== null));
	const optionIndex = $derived(new Map(options.map((r, i) => [r.key, i])));

	function icon(m: MailboxDto): IconName {
		if (isInbox(m)) return 'inbox';
		if (m.role === 'trash') return 'trash';
		if (m.role === 'archive' || m.role === 'all') return 'archive';
		if (m.role === 'junk') return 'alert';
		if (m.role === 'drafts') return 'pencil';
		if (m.role === 'sent') return 'send';
		return 'folder';
	}

	$effect(() => {
		if (target && !dialog.open) {
			filter = '';
			active = 0;
			dialog.showModal();
			input?.focus();
		} else if (!target && dialog.open) dialog.close();
	});

	$effect(() => {
		void filter;
		active = 0;
	});

	function close() {
		pickers.move = null;
	}

	/** A close event can arrive after the picker opened again; only a real close counts. */
	function onclose() {
		if (!dialog.open) close();
	}

	function move(m: MailboxDto) {
		const t = target;
		if (!t) return;
		const kind = isInbox(m) ? 'unarchive' : m.role === 'trash' ? 'trash' : 'move';
		if (kind !== 'move') runOp({ kind }, t);
		else {
			const own = new Set(t.rows.filter((r) => r.accountId === m.accountId).map((r) => r.id));
			const threadIds = own.size > 0 ? t.threadIds.filter((id) => own.has(id)) : t.threadIds;
			runOp({ kind, mailboxId: m.id }, { ...t, threadIds });
		}
		t.onapply?.();
		close();
	}

	function onkeydown(event: KeyboardEvent) {
		const chosen = options[active]?.item;
		if (event.key === 'ArrowDown') active = Math.min(options.length - 1, active + 1);
		else if (event.key === 'ArrowUp') active = Math.max(0, active - 1);
		else if (event.key === 'Enter' && chosen) move(chosen);
		else return;
		event.preventDefault();
	}
</script>

<dialog
	bind:this={dialog}
	aria-labelledby="move-picker-title"
	{onclose}
	onclick={(e) => {
		if (e.target === dialog) close();
	}}
>
	<header>
		<h2 id="move-picker-title">Move to</h2>
		{#if target}
			<span class="count">
				{target.threadIds.length} conversation{target.threadIds.length === 1 ? '' : 's'}
			</span>
		{/if}
	</header>
	<div class="search">
		<Icon name="search" size={18} />
		<input
			bind:this={input}
			bind:value={filter}
			placeholder="Find a folder"
			aria-label="Folder name"
			role="combobox"
			aria-expanded="true"
			aria-controls="move-picker-list"
			aria-activedescendant={options[active] ? `move-${active}` : undefined}
			autocomplete="off"
			{onkeydown}
		/>
	</div>
	<ul id="move-picker-list" role="listbox" aria-label="Folders">
		{#each rows as row (row.key)}
			{@const i = optionIndex.get(row.key)}
			{#if row.item && i !== undefined}
				{@const box = row.item}
				<li
					id="move-{i}"
					role="option"
					aria-selected={i === active}
					aria-label={row.path}
					class:active={i === active}
					style:--depth={row.depth}
					data-depth={row.depth}
					onmousedown={(e) => e.preventDefault()}
					onclick={() => move(box)}
					onkeydown={() => {}}
				>
					<Icon name={icon(box)} size={18} />
					<span class="name">{row.text}</span>
				</li>
			{:else}
				<li class="group" role="presentation" style:--depth={row.depth} data-depth={row.depth}>
					<Icon name="folder" size={18} />
					<span class="name">{row.text}</span>
				</li>
			{/if}
		{:else}
			<li class="none" role="presentation">No folder matches</li>
		{/each}
	</ul>
</dialog>

<style>
	dialog {
		width: min(380px, calc(100vw - 32px));
		margin-top: 12vh;
		padding: 0 0 8px;
		border: 1px solid var(--line);
		border-radius: var(--radius-lg);
		background: var(--surface-raised);
		color: var(--ink);
		box-shadow: var(--shadow-lg);
	}

	dialog::backdrop {
		background: rgb(8 10 14 / 0.35);
	}

	header {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		padding: 16px 18px 8px;
	}

	h2 {
		margin: 0;
		font-size: 15px;
		font-weight: 650;
	}

	.count {
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 12px;
	}

	.search {
		display: flex;
		align-items: center;
		gap: 8px;
		margin: 0 12px;
		padding: 0 10px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--muted);
	}

	.search:focus-within {
		border-color: var(--accent);
		box-shadow: 0 0 0 3px var(--accent-soft);
	}

	input {
		flex: 1;
		height: 38px;
		border: 0;
		outline: none;
		background: transparent;
		color: var(--ink);
	}

	ul {
		max-height: min(46vh, 360px);
		margin: 8px 0 0;
		padding: 0 6px;
		overflow-y: auto;
		list-style: none;
	}

	li {
		display: flex;
		align-items: center;
		gap: 12px;
		height: 38px;
		padding: 0 10px 0 calc(10px + var(--depth, 0) * 20px);
		border-radius: 8px;
		color: var(--ink-2);
		cursor: pointer;
	}

	li.active {
		background: var(--hover);
		box-shadow: inset 2px 0 0 var(--accent);
		color: var(--ink);
	}

	.name {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.group,
	.none {
		color: var(--muted);
		cursor: default;
	}
</style>
