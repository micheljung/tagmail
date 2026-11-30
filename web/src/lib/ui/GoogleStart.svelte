<script lang="ts">
	import type { AccountForm } from './accountForm';

	let {
		form = $bindable(),
		errors = {}
	}: {
		form: AccountForm;
		/** Messages by field name, from a 422 answer. */
		errors?: Record<string, string>;
	} = $props();
</script>

<div class="fields">
	<label>
		<span>Google address</span>
		<input type="email" bind:value={form.email} required autocomplete="email" spellcheck="false" />
		{#if errors.email}<em role="alert">{errors.email}</em>{/if}
	</label>
	<label>
		<span>Account name (optional)</span>
		<input bind:value={form.name} placeholder="Personal" autocomplete="off" />
		{#if errors.name}<em role="alert">{errors.name}</em>{/if}
	</label>
	<label>
		<span>Your name on sent mail (optional)</span>
		<input bind:value={form.displayName} autocomplete="name" />
		{#if errors.displayName}<em role="alert">{errors.displayName}</em>{/if}
	</label>
</div>

<style>
	.fields {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 14px 16px;
		max-width: 640px;
	}

	label {
		display: grid;
		gap: 5px;
		min-width: 0;
		font-size: 13px;
		color: var(--muted);
	}

	input {
		height: 36px;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
		font-size: 14px;
	}

	em {
		color: var(--danger);
		font-size: 12.5px;
		font-style: normal;
	}

	@media (max-width: 720px) {
		.fields {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
