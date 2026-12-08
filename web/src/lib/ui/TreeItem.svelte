<script lang="ts" module>
	export type LabelAction = 'add' | 'rename' | 'delete';
</script>

<script lang="ts">
	import type { LabelDto, MailboxDto } from '@tagmail/api-types';
	import { tick } from 'svelte';
	import { labelColor } from '../format';
	import type { TreeNode } from '../stores/tree';
	import { withAccount } from '../views';
	import Icon from './Icon.svelte';
	import UnreadCount from './UnreadCount.svelte';
	import TreeItem from './TreeItem.svelte';
	import { collapsedTree, toggleTreeNode, treeNodeId } from './treeCollapse.svelte';

	let {
		node,
		scope,
		depth = 0,
		indent = 16,
		account = null,
		currentMailbox,
		currentLabel,
		onnavigate,
		onlabelaction,
		busy = () => false,
		onconvert,
		convertible = () => false,
		folderBusy = () => false
	}: {
		node: TreeNode;
		/** Keeps the collapse state of trees that share paths apart. */
		scope: string;
		depth?: number;
		/** Left padding of the top level, in px. */
		indent?: number;
		/** Label links open the label within this account. */
		account?: number | null;
		currentMailbox: number | null;
		/** The open label's key when the open view matches this tree's account scope. */
		currentLabel: string | null;
		onnavigate: () => void;
		/** Gives label rows their menu; leave out for none. */
		onlabelaction?: (action: LabelAction, label: LabelDto) => void;
		/** A label with a job still running on the server. */
		busy?: (key: string) => boolean;
		/** Gives folder rows a "Convert to label…" menu; leave out for none. */
		onconvert?: (folder: MailboxDto) => void;
		/** Whether the folder can be converted here and now (role, archive mode, offline). */
		convertible?: (folder: MailboxDto) => boolean;
		/** A folder with a job still running on the server. */
		folderBusy?: (folder: MailboxDto) => boolean;
	} = $props();

	const STEP = 16;
	const uid = $props.id();
	const childrenId = `tree-${uid}`;
	const menuId = `tree-menu-${uid}`;
	const folderMenuId = `tree-folder-menu-${uid}`;

	const id = $derived(treeNodeId(scope, node.path));
	const parent = $derived(node.children.length > 0);
	const open = $derived(!collapsedTree.has(id));
	const synthetic = $derived(!node.folder && !node.label);
	/** The twisty sits on the node's first row only. */
	const twistOnLabel = $derived(parent && !node.folder);
	const pad = $derived(indent + depth * STEP);
	const holdsFolders = $derived(hasFolder(node));

	/** Which row's menu is open: a node can be a folder and a label. */
	let menuOpen = $state<'folder' | 'label' | null>(null);
	let menu: HTMLDivElement | undefined = $state();

	function hasFolder(n: TreeNode): boolean {
		return !!n.folder || n.children.some(hasFolder);
	}

	function labelHref(l: LabelDto): string {
		const path = `/label/${encodeURIComponent(l.key)}`;
		return account === null ? path : withAccount(path, account);
	}

	async function openMenu(which: 'folder' | 'label') {
		menuOpen = which;
		await tick();
		menu?.querySelector<HTMLElement>('[role=menuitem]')?.focus();
	}

	function closeMenu() {
		const which = menuOpen;
		menuOpen = null;
		document.getElementById(`${which === 'folder' ? folderMenuId : menuId}-button`)?.focus();
	}

	function closeOnLeave(e: FocusEvent & { currentTarget: HTMLElement }) {
		if (menuOpen && !e.currentTarget.contains(e.relatedTarget as Node | null)) menuOpen = null;
	}

	function onMenuKey(e: KeyboardEvent) {
		const items = [...(menu?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])];
		const at = items.indexOf(document.activeElement as HTMLElement);
		if (e.key === 'Escape') closeMenu();
		else if (e.key === 'ArrowDown') items[(at + 1) % items.length]?.focus();
		else if (e.key === 'ArrowUp') items[(at - 1 + items.length) % items.length]?.focus();
		else if (e.key === 'Tab') menuOpen = null;
		else return;
		if (e.key !== 'Tab') {
			e.preventDefault();
			e.stopPropagation();
		}
	}

	function pick(action: LabelAction, label: LabelDto) {
		menuOpen = null;
		onlabelaction?.(action, label);
	}

	function convert(folder: MailboxDto) {
		menuOpen = null;
		onconvert?.(folder);
	}
</script>

{#snippet twisty()}
	<button
		class="twist"
		style:left="{pad - STEP}px"
		aria-label="Toggle {node.path}"
		title={open ? 'Collapse' : 'Expand'}
		aria-expanded={open}
		aria-controls={childrenId}
		onclick={() => toggleTreeNode(id)}
	>
		<Icon name={open ? 'down' : 'right'} size={14} />
	</button>
{/snippet}

{#snippet kebab(
	name: string,
	title: string,
	disabled: boolean,
	controls: string,
	which: 'folder' | 'label'
)}
	<button
		class="kebab"
		id="{controls}-button"
		aria-label={name}
		{title}
		aria-haspopup="menu"
		aria-expanded={menuOpen === which}
		aria-controls={menuOpen === which ? controls : undefined}
		{disabled}
		onclick={() => (menuOpen === which ? closeMenu() : void openMenu(which))}
	>
		<svg width="18" height="18" viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
			<circle cx="12" cy="5.5" r="1.7" />
			<circle cx="12" cy="12" r="1.7" />
			<circle cx="12" cy="18.5" r="1.7" />
		</svg>
	</button>
{/snippet}

<li>
	{#if synthetic}
		<div class="row">
			<button
				class="entry synthetic"
				style:padding-left="{pad}px"
				aria-expanded={open}
				aria-controls={childrenId}
				data-synthetic
				onclick={() => toggleTreeNode(id)}
			>
				<span class="chevron" style:left="{pad - STEP}px" aria-hidden="true">
					<Icon name={open ? 'down' : 'right'} size={14} />
				</span>
				{#if holdsFolders}
					<Icon name="folder" />
				{:else}
					<span class="tag hollow" aria-hidden="true"></span>
				{/if}
				<span>{node.segment}</span>
			</button>
		</div>
	{/if}
	{#if node.folder}
		{@const folder = node.folder}
		{@const hasMenu = !!onconvert && convertible(folder)}
		{@const working = folderBusy(folder)}
		<div class="row" class:menu-open={menuOpen === 'folder'} onfocusout={closeOnLeave}>
			<a
				class="entry"
				class:with-menu={hasMenu}
				class:unread={folder.unread > 0}
				href="/mailbox/{folder.id}"
				style:padding-left="{pad}px"
				aria-current={currentMailbox === folder.id ? 'page' : undefined}
				aria-busy={working || undefined}
				data-folder={folder.id}
				onclick={onnavigate}
			>
				<Icon name="folder" />
				<span>{node.segment}</span>
				<UnreadCount count={folder.unread} />
			</a>
			{#if parent}{@render twisty()}{/if}
			{#if hasMenu}
				{@render kebab(
					`Folder actions for ${folder.path}`,
					working ? 'Working on the server…' : 'Folder actions',
					working,
					folderMenuId,
					'folder'
				)}
				{#if menuOpen === 'folder'}
					<div
						class="menu"
						id={folderMenuId}
						role="menu"
						aria-label="Folder actions for {folder.path}"
						tabindex="-1"
						bind:this={menu}
						onkeydown={onMenuKey}
					>
						<button role="menuitem" onclick={() => convert(folder)}>
							<Icon name="tag" size={18} />Convert to label…
						</button>
					</div>
				{/if}
			{/if}
		</div>
	{/if}
	{#if node.label}
		{@const label = node.label}
		{@const working = busy(label.key)}
		<div class="row" class:menu-open={menuOpen === 'label'} onfocusout={closeOnLeave}>
			<a
				class="entry"
				class:with-menu={!!onlabelaction}
				href={labelHref(label)}
				style:padding-left="{pad}px"
				aria-current={currentLabel === label.key ? 'page' : undefined}
				aria-busy={working || undefined}
				data-label={label.key}
				onclick={onnavigate}
			>
				<span class="tag" style:--c={labelColor(label.key, label.color)} aria-hidden="true"></span>
				<span>{node.segment}</span>
			</a>
			{#if twistOnLabel}{@render twisty()}{/if}
			{#if onlabelaction}
				{@render kebab(
					`Actions for ${label.name}`,
					working ? 'Working on the server…' : 'Label actions',
					working,
					menuId,
					'label'
				)}
				{#if menuOpen === 'label'}
					<div
						class="menu"
						id={menuId}
						role="menu"
						aria-label="Actions for {label.name}"
						tabindex="-1"
						bind:this={menu}
						onkeydown={onMenuKey}
					>
						<button role="menuitem" onclick={() => pick('add', label)}>
							<Icon name="plus" size={18} />Add sub-label
						</button>
						<button role="menuitem" onclick={() => pick('rename', label)}>
							<Icon name="pencil" size={18} />Rename
						</button>
						<button role="menuitem" onclick={() => pick('delete', label)}>
							<Icon name="trash" size={18} />Delete
						</button>
					</div>
				{/if}
			{/if}
		</div>
	{/if}
	{#if parent && open}
		<ul id={childrenId} aria-label={node.path}>
			{#each node.children as child (child.path)}
				<TreeItem
					node={child}
					{scope}
					depth={depth + 1}
					{indent}
					{account}
					{currentMailbox}
					{currentLabel}
					{onnavigate}
					{onlabelaction}
					{busy}
					{onconvert}
					{convertible}
					{folderBusy}
				/>
			{/each}
		</ul>
	{/if}
</li>

<style>
	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.row {
		position: relative;
	}

	.entry {
		display: flex;
		align-items: center;
		gap: 14px;
		width: 100%;
		height: 34px;
		padding-right: 14px;
		border: 0;
		border-radius: 0 999px 999px 0;
		background: none;
		color: var(--ink-2);
		font: inherit;
		font-weight: 520;
		text-align: left;
		text-decoration: none;
	}

	.entry span:not(.tag, .chevron) {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.entry.with-menu {
		padding-right: 38px;
	}

	.entry:hover {
		background: var(--hover);
	}

	.entry.unread {
		color: var(--ink);
		font-weight: 680;
	}

	.entry[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 680;
	}

	.synthetic {
		position: relative;
		color: var(--muted);
		cursor: pointer;
	}

	.chevron,
	.twist {
		position: absolute;
		top: 0;
		display: grid;
		place-items: center;
		width: 16px;
		height: 100%;
		color: var(--muted);
	}

	.twist {
		padding: 0;
		border: 0;
		border-radius: 4px;
		background: none;
		cursor: pointer;
	}

	.twist:hover {
		color: var(--ink);
	}

	.tag {
		flex: none;
		width: 16px;
		height: 12px;
		margin: 0 2px;
		clip-path: polygon(5px 0, 100% 0, 100% 100%, 5px 100%, 0 50%);
		border-radius: 0 3px 3px 0;
		background: var(--c);
	}

	.tag.hollow {
		background: var(--line-strong);
	}

	.kebab {
		position: absolute;
		top: 50%;
		right: 6px;
		display: grid;
		place-items: center;
		width: 28px;
		height: 28px;
		padding: 0;
		border: 0;
		border-radius: 50%;
		background: none;
		color: var(--muted);
		cursor: pointer;
		opacity: 0;
		transform: translateY(-50%);
	}

	.row:hover .kebab,
	.row:focus-within .kebab,
	.menu-open .kebab {
		opacity: 1;
	}

	.kebab:hover {
		background: var(--hover);
		color: var(--ink);
	}

	.kebab:disabled {
		cursor: default;
		opacity: 0.4;
	}

	.menu {
		position: absolute;
		top: calc(100% - 2px);
		right: 6px;
		z-index: 4;
		display: flex;
		flex-direction: column;
		min-width: 190px;
		padding: 6px 0;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		background: var(--surface);
		box-shadow: var(--shadow-lg);
		color: var(--ink);
	}

	.menu button {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 40px;
		padding: 0 16px;
		border: 0;
		background: none;
		color: inherit;
		font: inherit;
		text-align: left;
		cursor: pointer;
	}

	.menu button:hover,
	.menu button:focus-visible {
		background: var(--hover);
	}

	@media (pointer: coarse), (max-width: 720px) {
		.entry {
			height: 44px;
		}

		.kebab {
			opacity: 1;
		}

		.menu button {
			min-height: 48px;
		}
	}
</style>
