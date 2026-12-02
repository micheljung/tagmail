<script lang="ts">
	import type { ContactSuggestionDto } from '@tagmail/api-types';
	import { quotedAddress, recipientOf } from '../contacts/contacts';
	import SuggestList from '../contacts/SuggestList.svelte';
	import { Suggester } from '../contacts/suggester.svelte';
	import { contacts } from '../stores';
	import { api } from '../transport';
	import Icon from '../ui/Icon.svelte';
	import { formatRecipient, type Recipient } from './addresses';

	let {
		label,
		recipients,
		onadd,
		onremove,
		children
	}: {
		label: string;
		recipients: Recipient[];
		onadd: (text: string) => void;
		onremove: (index: number) => void;
		children?: import('svelte').Snippet;
	} = $props();

	let text = $state('');
	let input: HTMLInputElement;
	const suggester = new Suggester(
		(q, limit, signal) => api.suggestContacts(q, limit, signal),
		() => recipients.map((r) => r.email)
	);

	export function focus(): void {
		input.focus();
	}

	function commit() {
		suggester.close();
		if (!text.trim()) return;
		onadd(text);
		text = '';
	}

	function pick(s: ContactSuggestionDto) {
		suggester.close();
		onadd(quotedAddress(recipientOf(s.name, s.email)));
		text = '';
		input.focus();
	}

	function onkeydown(event: KeyboardEvent) {
		if (suggester.open && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
			event.preventDefault();
			suggester.move(event.key === 'ArrowDown' ? 1 : -1);
			return;
		}
		if (suggester.open && event.key === 'Escape') {
			// The list closes; the compose window or dialog stays.
			event.preventDefault();
			event.stopPropagation();
			suggester.close();
			return;
		}
		if (event.key === 'Enter' || event.key === 'Tab') {
			const s = suggester.pick(text);
			if (s) {
				if (event.key === 'Enter') event.preventDefault();
				pick(s);
				return;
			}
			if (event.key === 'Tab') return;
		}
		if (event.key === 'Enter' || event.key === ',' || event.key === ';') {
			if (!text.trim()) return;
			event.preventDefault();
			commit();
		} else if (event.key === 'Backspace' && text === '' && recipients.length > 0) {
			onremove(recipients.length - 1);
		}
	}

	/**
	 * Bound on the input itself: delegated handlers run only at the root,
	 * after the compose window's Escape has closed it.
	 */
	function listenKeys(node: HTMLInputElement) {
		node.addEventListener('keydown', onkeydown);
		return () => node.removeEventListener('keydown', onkeydown);
	}

	function onpaste(event: ClipboardEvent) {
		const pasted = event.clipboardData?.getData('text/plain') ?? '';
		if (!/[,;\n]/.test(pasted)) return;
		event.preventDefault();
		suggester.close();
		onadd(text + pasted);
		text = '';
	}
</script>

<div class="field" role="group" aria-label={label}>
	<span class="label">{label}</span>
	<ul class="chips">
		{#each recipients as r, i (r.email + i)}
			{@const known = contacts.byEmail(r.email)}
			<li
				class="chip"
				class:bad={!r.valid}
				class:known
				title={r.valid ? r.email : 'Not a valid address'}
			>
				<span class="name">{r.name || known?.name || r.email}</span>
				{#if !r.valid}<span class="sr-only">(not a valid address)</span>{/if}
				<button type="button" aria-label="Remove {formatRecipient(r)}" onclick={() => onremove(i)}>
					<Icon name="close" size={13} />
				</button>
			</li>
		{/each}
		<li class="grow">
			<input
				bind:this={input}
				bind:value={text}
				type="text"
				inputmode="email"
				autocomplete="off"
				spellcheck="false"
				role="combobox"
				aria-label="{label} recipients"
				aria-autocomplete="list"
				aria-expanded={suggester.open}
				aria-controls={suggester.listId}
				aria-activedescendant={suggester.activeId}
				{@attach listenKeys}
				{onpaste}
				oninput={() => suggester.input(text)}
				onblur={() => {
					if (!suggester.pressing) commit();
				}}
			/>
		</li>
	</ul>
	{@render children?.()}
	<SuggestList {suggester} label="{label} suggestions" onpick={pick} />
</div>

<style>
	.field {
		position: relative;
		display: flex;
		align-items: flex-start;
		gap: 8px;
		min-height: 40px;
		padding: 4px 12px 4px 16px;
		border-bottom: 1px solid var(--line);
	}

	.label {
		flex: none;
		width: 30px;
		padding-top: 8px;
		color: var(--muted);
		font-size: 13px;
	}

	.chips {
		display: flex;
		flex: 1;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px;
		min-width: 0;
		margin: 0;
		padding: 2px 0;
		list-style: none;
	}

	.chip {
		display: inline-flex;
		align-items: center;
		gap: 2px;
		max-width: 100%;
		height: 26px;
		padding: 0 2px 0 10px;
		border: 1px solid var(--line-strong);
		border-radius: 999px;
		background: var(--surface-2);
		font-size: 13px;
		animation: pop 120ms var(--ease);
	}

	@keyframes pop {
		from {
			transform: scale(0.92);
			opacity: 0;
		}
	}

	.chip.bad {
		border-color: var(--danger);
		background: var(--danger-soft);
		color: var(--danger);
		text-decoration: underline wavy;
		text-decoration-thickness: 1px;
		text-underline-offset: 3px;
	}

	.name {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.chip button {
		display: grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: inherit;
		opacity: 0.7;
		cursor: pointer;
	}

	.chip button:hover {
		background: var(--hover);
		opacity: 1;
	}

	.grow {
		flex: 1;
		min-width: 120px;
	}

	input {
		width: 100%;
		height: 30px;
		border: 0;
		outline: none;
		background: transparent;
	}
</style>
