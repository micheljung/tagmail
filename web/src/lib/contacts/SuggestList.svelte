<script lang="ts">
	import type { ContactSuggestionDto } from '@tagmail/api-types';
	import Icon from '../ui/Icon.svelte';
	import ContactAvatar from './ContactAvatar.svelte';
	import type { Suggester } from './suggester.svelte';

	let {
		suggester,
		label,
		onpick
	}: {
		suggester: Suggester;
		label: string;
		onpick: (s: ContactSuggestionDto) => void;
	} = $props();

	let list = $state<HTMLUListElement>();
	/** The option a pointer went down on; released elsewhere, nothing is picked. */
	let pressed = -1;

	// Keeps the highlighted option in view while arrowing through a long list.
	$effect(() => {
		const id = suggester.activeId;
		if (id) list?.querySelector(`#${CSS.escape(id)}`)?.scrollIntoView({ block: 'nearest' });
	});
</script>

<!-- Always present, so the input's aria-controls names an element; hidden while closed. -->
<ul
	class="suggest"
	id={suggester.listId}
	role="listbox"
	aria-label={label}
	hidden={!suggester.open}
	bind:this={list}
>
	{#each suggester.items as s, i (s.email)}
		<!-- The combobox input keeps focus and handles the keys (WAI-ARIA combobox pattern). -->
		<li
			id={suggester.optionId(i)}
			role="option"
			aria-selected={i === suggester.active}
			class:active={i === suggester.active}
			onpointerdown={(e) => {
				// Keeps focus in the input: a tap must not blur-commit the typed text.
				e.preventDefault();
				suggester.press();
				pressed = i;
			}}
			onpointercancel={() => {
				pressed = -1;
				suggester.release();
			}}
			onpointermove={() => (suggester.active = i)}
			onpointerup={() => {
				// Picked on release: touch WebKit sends no click after a prevented press.
				if (pressed !== i) return;
				pressed = -1;
				suggester.release();
				onpick(s);
			}}
		>
			<ContactAvatar name={s.name || s.email} seed={s.email} size={32} />
			<span class="text">
				<span class="name">{s.name || s.email}</span>
				{#if s.name}<span class="email">{s.email}</span>{/if}
			</span>
			{#if s.source === 'contact'}
				<span class="kind" title="In your contacts">
					<Icon name="contacts" size={16} label="Contact" />
				</span>
			{:else}
				<span class="kind recent">Recent</span>
			{/if}
		</li>
	{/each}
</ul>
<span class="sr-only" role="status" aria-live="polite">
	{suggester.open
		? `${suggester.items.length} ${suggester.items.length === 1 ? 'suggestion' : 'suggestions'}`
		: ''}
</span>

<style>
	.suggest[hidden] {
		display: none;
	}

	.suggest {
		position: absolute;
		top: calc(100% - 2px);
		left: 8px;
		right: 8px;
		z-index: 10;
		max-height: min(320px, 50dvh);
		margin: 0;
		padding: 6px 0;
		overflow-y: auto;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		background: var(--surface-raised);
		box-shadow: var(--shadow-lg);
		list-style: none;
		animation: drop 120ms var(--ease);
	}

	@keyframes drop {
		from {
			transform: translateY(-4px);
			opacity: 0;
		}
	}

	li {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 48px;
		padding: 6px 14px;
		cursor: pointer;
	}

	li.active {
		background: var(--hover);
	}

	.text {
		display: grid;
		flex: 1;
		min-width: 0;
	}

	.name,
	.email {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.name {
		color: var(--ink);
		font-weight: 560;
	}

	.email {
		color: var(--muted);
		font-size: 12.5px;
	}

	.kind {
		flex: none;
		color: var(--accent);
	}

	.kind.recent {
		padding: 2px 8px;
		border-radius: 999px;
		background: var(--surface-2);
		color: var(--muted);
		font-size: 11.5px;
		font-weight: 600;
	}

	@media (forced-colors: active) {
		li.active {
			outline: 2px solid Highlight;
			outline-offset: -2px;
		}
	}
</style>
