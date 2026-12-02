<script lang="ts">
	import { tick } from 'svelte';
	import Icon, { type IconName } from '../ui/Icon.svelte';
	import { FIELD_LABELS, type FieldRow } from './contacts';

	let {
		rows = $bindable(),
		kind,
		noun,
		icon,
		invalid = null
	}: {
		rows: FieldRow[];
		kind: 'email' | 'phone' | 'address';
		/** "email", "phone", "address": names the inputs and buttons. */
		noun: string;
		icon: IconName;
		/** The row index to flag as invalid. */
		invalid?: number | null;
	} = $props();

	const id = $props.id();
	let host = $state<HTMLDivElement>();

	async function add() {
		rows.push({ value: '', label: '' });
		await tick();
		host?.querySelector<HTMLElement>(`[data-row="${rows.length - 1}"]`)?.focus();
	}

	async function remove(index: number) {
		rows.splice(index, 1);
		await tick();
		const next = host?.querySelector<HTMLElement>(
			`[data-row="${Math.min(index, rows.length - 1)}"]`
		);
		(next ?? host?.querySelector<HTMLElement>('.add'))?.focus();
	}

	const capital = $derived(noun[0].toUpperCase() + noun.slice(1));
</script>

<div class="rows" bind:this={host}>
	<span class="icon" aria-hidden="true"><Icon name={icon} size={20} /></span>
	<div class="stack">
		{#each rows as row, i (i)}
			<div class="row">
				{#if kind === 'address'}
					<textarea
						bind:value={row.value}
						data-row={i}
						rows="2"
						aria-label="{capital} {i + 1}"
						placeholder="Street, city, postal code"></textarea>
				{:else}
					<input
						bind:value={row.value}
						data-row={i}
						id="{id}-{i}"
						type={kind === 'email' ? 'email' : 'tel'}
						inputmode={kind === 'email' ? 'email' : 'tel'}
						autocomplete="off"
						spellcheck="false"
						aria-label="{capital} {i + 1}"
						aria-invalid={invalid === i || undefined}
						placeholder={kind === 'email' ? 'name@example.com' : '+41 44 123 45 67'}
					/>
				{/if}
				<input
					class="label"
					bind:value={row.label}
					list="{id}-labels"
					aria-label="Label of {noun} {i + 1}"
					placeholder="Label"
				/>
				<button
					type="button"
					class="remove"
					aria-label="Remove {noun} {i + 1}"
					title="Remove"
					onclick={() => remove(i)}
				>
					<Icon name="close" size={16} />
				</button>
			</div>
		{/each}
		<button type="button" class="add" onclick={add}>
			<Icon name="plus" size={16} />Add {noun}
		</button>
	</div>
	<datalist id="{id}-labels">
		{#each FIELD_LABELS as label (label)}<option value={label}></option>{/each}
	</datalist>
</div>

<style>
	.rows {
		display: grid;
		grid-template-columns: 24px minmax(0, 1fr);
		gap: 16px;
		align-items: start;
	}

	.icon {
		padding-top: 9px;
		color: var(--muted);
	}

	.stack {
		display: grid;
		gap: 8px;
	}

	.row {
		display: grid;
		grid-template-columns: minmax(0, 1fr) 120px 36px;
		gap: 8px;
		align-items: start;
	}

	input,
	textarea {
		width: 100%;
		min-height: 38px;
		padding: 8px 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
	}

	textarea {
		resize: vertical;
	}

	input:focus,
	textarea:focus {
		border-color: var(--accent);
		outline: none;
		background: var(--surface);
	}

	input[aria-invalid='true'] {
		border-color: var(--danger);
		background: var(--danger-soft);
	}

	.remove {
		display: grid;
		place-items: center;
		width: 36px;
		height: 38px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: var(--muted);
		cursor: pointer;
	}

	.remove:hover {
		background: var(--hover);
		color: var(--ink);
	}

	.add {
		display: inline-flex;
		align-items: center;
		justify-self: start;
		gap: 6px;
		height: 32px;
		padding: 0 12px 0 8px;
		border: 0;
		border-radius: 999px;
		background: none;
		color: var(--accent);
		font-weight: 600;
		cursor: pointer;
	}

	.add:hover {
		background: var(--accent-soft);
	}

	@media (max-width: 720px) {
		.row {
			grid-template-columns: minmax(0, 1fr) 44px;
		}

		.row .label {
			grid-row: 2;
		}

		.remove,
		.add {
			min-height: 44px;
			height: 44px;
		}

		.remove {
			width: 44px;
		}

		input,
		textarea {
			min-height: 44px;
		}
	}
</style>
