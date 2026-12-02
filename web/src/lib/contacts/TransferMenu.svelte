<script lang="ts">
	import { tick } from 'svelte';
	import { contacts, toasts } from '../stores';
	import { api } from '../transport';
	import { errorText } from '../ui/errors';
	import Icon from '../ui/Icon.svelte';

	const EXPORT_FILE = 'contacts.vcf';

	let open = $state(false);
	let busy = $state(false);
	let button = $state<HTMLButtonElement>();
	let menu = $state<HTMLDivElement>();
	let fileInput = $state<HTMLInputElement>();

	/** Opens the file picker for a `.vcf` import; the empty state offers it too. */
	export function chooseImport(): void {
		fileInput?.click();
	}

	async function show() {
		open = true;
		await tick();
		menu?.querySelector<HTMLElement>('[role=menuitem]')?.focus();
	}

	function hide(focus = true) {
		open = false;
		if (focus) button?.focus();
	}

	function onkeydown(e: KeyboardEvent) {
		const items = [...(menu?.querySelectorAll<HTMLElement>('[role=menuitem]') ?? [])];
		const at = items.indexOf(document.activeElement as HTMLElement);
		if (e.key === 'Escape') hide();
		else if (e.key === 'ArrowDown') items[(at + 1) % items.length]?.focus();
		else if (e.key === 'ArrowUp') items[(at - 1 + items.length) % items.length]?.focus();
		else if (e.key === 'Home') items[0]?.focus();
		else if (e.key === 'End') items[items.length - 1]?.focus();
		else if (e.key === 'Tab') hide(false);
		else return;
		if (e.key !== 'Tab') {
			e.preventDefault();
			e.stopPropagation();
		}
	}

	async function importFile(file: File) {
		busy = true;
		try {
			const r = await api.importContacts(await file.text());
			await contacts.load();
			const parts = [`${r.created} new`, `${r.updated} updated`];
			if (r.skipped > 0) parts.push(`${r.skipped} skipped`);
			toasts.show(`Imported contacts: ${parts.join(', ')}`);
		} catch (e) {
			toasts.show(`Couldn't import “${file.name}”: ${errorText(e)}`, { tone: 'error' });
		} finally {
			busy = false;
		}
	}

	async function exportAll() {
		hide();
		busy = true;
		try {
			const url = URL.createObjectURL(await api.exportContacts());
			const link = document.createElement('a');
			link.href = url;
			link.download = EXPORT_FILE;
			link.click();
			URL.revokeObjectURL(url);
		} catch (e) {
			toasts.show(`Couldn't export contacts: ${errorText(e)}`, { tone: 'error' });
		} finally {
			busy = false;
		}
	}
</script>

<svelte:window
	onpointerdown={(e) => {
		if (open && !(e.target instanceof Node && button?.parentElement?.contains(e.target)))
			hide(false);
	}}
/>

<div class="wrap">
	<button
		class="icon-btn"
		aria-label="Import and export"
		title="Import and export"
		aria-haspopup="menu"
		aria-expanded={open}
		aria-controls="contacts-transfer"
		disabled={busy}
		bind:this={button}
		onclick={() => (open ? hide() : void show())}
	>
		<svg width="20" height="20" viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
			<circle cx="12" cy="5.5" r="1.7" />
			<circle cx="12" cy="12" r="1.7" />
			<circle cx="12" cy="18.5" r="1.7" />
		</svg>
	</button>
	{#if open}
		<div
			class="menu"
			id="contacts-transfer"
			role="menu"
			aria-label="Import and export"
			tabindex="-1"
			bind:this={menu}
			{onkeydown}
		>
			<button
				role="menuitem"
				onclick={() => {
					hide();
					chooseImport();
				}}
			>
				<Icon name="upload" size={18} />Import from vCard…
			</button>
			<button role="menuitem" onclick={exportAll} disabled={contacts.contacts.length === 0}>
				<Icon name="download" size={18} />Export all as vCard
			</button>
		</div>
	{/if}
	<input
		bind:this={fileInput}
		class="sr-only"
		type="file"
		accept=".vcf,.vcard,text/vcard,text/x-vcard"
		tabindex="-1"
		aria-label="vCard file to import"
		onchange={() => {
			const file = fileInput?.files?.[0];
			if (fileInput) fileInput.value = '';
			if (file) void importFile(file);
		}}
	/>
</div>

<style>
	.wrap {
		position: relative;
	}

	.icon-btn {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: var(--ink-2);
		cursor: pointer;
	}

	.icon-btn:hover {
		background: var(--hover);
	}

	.menu {
		position: absolute;
		top: calc(100% + 4px);
		right: 0;
		z-index: 5;
		display: flex;
		flex-direction: column;
		min-width: 240px;
		padding: 6px 0;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		background: var(--surface-raised);
		box-shadow: var(--shadow-lg);
	}

	.menu button {
		display: flex;
		align-items: center;
		gap: 14px;
		min-height: 44px;
		padding: 0 18px;
		border: 0;
		background: none;
		color: var(--ink);
		text-align: left;
		cursor: pointer;
	}

	.menu button:hover:not(:disabled),
	.menu button:focus-visible {
		background: var(--hover);
	}

	.menu button:disabled {
		color: var(--faint);
		cursor: default;
	}

	@media (pointer: coarse), (max-width: 720px) {
		.icon-btn {
			width: 44px;
			height: 44px;
		}

		.menu button {
			min-height: 48px;
		}
	}
</style>
