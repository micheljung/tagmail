<script lang="ts">
	import { tick, type Snippet } from 'svelte';
	import { ApiError } from '../transport';
	import { errorText } from '../ui/errors';
	import Icon from '../ui/Icon.svelte';
	import ContactAvatar from './ContactAvatar.svelte';
	import { problemOf, type ContactForm } from './contacts';
	import FieldRows from './FieldRows.svelte';

	let {
		form = $bindable(),
		title,
		seed,
		onsave,
		oncancel,
		target
	}: {
		form: ContactForm;
		title: string;
		/** The avatar colour's seed while the form has no email yet. */
		seed: string;
		/** Resolves when saved; a rejection is shown on the form. */
		onsave: () => Promise<void>;
		oncancel: () => void;
		/** Where the contact is saved, shown under the title. */
		target?: Snippet;
	} = $props();

	const id = $props.id();
	const MONTHS = Array.from({ length: 12 }, (_, m) =>
		new Date(Date.UTC(2000, m, 1)).toLocaleDateString(undefined, { month: 'long', timeZone: 'UTC' })
	);

	let host = $state<HTMLFormElement>();
	let busy = $state(false);
	let error = $state<{ field: string | null; message: string } | null>(null);

	const preview = $derived(
		form.displayName.trim() ||
			[form.given, form.family]
				.map((t) => t.trim())
				.filter(Boolean)
				.join(' ') ||
			form.org.trim() ||
			form.emails.find((e) => e.value.trim())?.value.trim() ||
			''
	);
	const invalidEmail = $derived(
		error?.field?.startsWith('email-') ? Number(error.field.slice(6)) : null
	);

	$effect(() => {
		host?.querySelector<HTMLElement>('input')?.focus();
	});

	async function focusField(field: string | null) {
		await tick();
		const target =
			field === null
				? null
				: field.startsWith('email-')
					? host?.querySelector<HTMLElement>(`[data-kind=email] [data-row="${field.slice(6)}"]`)
					: host?.querySelector<HTMLElement>(`[name="${field}"]`);
		(target ?? host?.querySelector<HTMLElement>('.error'))?.focus();
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (busy) return;
		const problem = problemOf(form);
		if (problem) {
			error = problem;
			await focusField(problem.field);
			return;
		}
		busy = true;
		error = null;
		try {
			await onsave();
		} catch (err) {
			const field = err instanceof ApiError && err.field ? err.field : null;
			error = { field: field === 'emails' ? 'email-0' : field, message: errorText(err) };
			await focusField(error.field);
		} finally {
			busy = false;
		}
	}
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<form
	class="editor"
	bind:this={host}
	onsubmit={submit}
	onkeydown={(e) => {
		if (e.key === 'Escape' && !e.defaultPrevented) {
			e.preventDefault();
			oncancel();
		}
	}}
	aria-labelledby="{id}-title"
	novalidate
>
	<header>
		<ContactAvatar name={preview || '?'} seed={form.emails[0]?.value || seed} size={56} />
		<h1 id="{id}-title">{title}</h1>
	</header>
	{@render target?.()}

	{#if error}
		<p class="error" role="alert" tabindex="-1">{error.message}</p>
	{/if}

	<div class="group">
		<span class="icon" aria-hidden="true"><Icon name="account" size={20} /></span>
		<div class="pair">
			<label>
				<span>First name</span>
				<input
					name="given"
					bind:value={form.given}
					autocomplete="off"
					aria-invalid={error?.field === 'given' || undefined}
				/>
			</label>
			<label>
				<span>Last name</span>
				<input name="family" bind:value={form.family} autocomplete="off" />
			</label>
			<label class="wide">
				<span>Shown as <small>optional, instead of first and last name</small></span>
				<input name="displayName" bind:value={form.displayName} autocomplete="off" />
			</label>
		</div>
	</div>

	<div class="group">
		<span class="icon" aria-hidden="true"><Icon name="building" size={20} /></span>
		<div class="pair">
			<label>
				<span>Company</span>
				<input name="org" bind:value={form.org} autocomplete="off" />
			</label>
			<label>
				<span>Job title</span>
				<input name="title" bind:value={form.title} autocomplete="off" />
			</label>
		</div>
	</div>

	<fieldset data-kind="email">
		<legend>Email</legend>
		<FieldRows
			bind:rows={form.emails}
			kind="email"
			noun="email"
			icon="mail"
			invalid={invalidEmail}
		/>
	</fieldset>

	<fieldset>
		<legend>Phone</legend>
		<FieldRows bind:rows={form.phones} kind="phone" noun="phone" icon="phone" />
	</fieldset>

	<fieldset>
		<legend>Address</legend>
		<FieldRows bind:rows={form.addresses} kind="address" noun="address" icon="pin" />
	</fieldset>

	<fieldset class="group">
		<legend class="sr-only">Birthday</legend>
		<span class="icon" aria-hidden="true"><Icon name="cake" size={20} /></span>
		<div class="birthday">
			<label>
				<span>Birthday</span>
				<input
					name="birthday"
					bind:value={form.birthday.day}
					inputmode="numeric"
					maxlength="2"
					placeholder="Day"
					aria-label="Birthday day"
					aria-invalid={error?.field === 'birthday' || undefined}
				/>
			</label>
			<label>
				<span class="sr-only">Month</span>
				<select bind:value={form.birthday.month} aria-label="Birthday month">
					<option value="">Month</option>
					{#each MONTHS as name, m (m)}<option value={String(m + 1)}>{name}</option>{/each}
				</select>
			</label>
			<label>
				<span class="sr-only">Year</span>
				<input
					bind:value={form.birthday.year}
					inputmode="numeric"
					maxlength="4"
					placeholder="Year (optional)"
					aria-label="Birthday year"
				/>
			</label>
		</div>
	</fieldset>

	<div class="group">
		<span class="icon" aria-hidden="true"><Icon name="note" size={20} /></span>
		<label class="notes">
			<span>Notes</span>
			<textarea name="notes" bind:value={form.notes} rows="3"></textarea>
		</label>
	</div>

	<div class="group">
		<span class="icon" aria-hidden="true"><Icon name="star" size={20} /></span>
		<label class="check">
			<input type="checkbox" bind:checked={form.favorite} />
			<span>Favorite</span>
		</label>
	</div>

	<div class="actions">
		<button class="btn" type="button" onclick={oncancel}>Cancel</button>
		<button class="btn primary" type="submit" disabled={busy}>{busy ? 'Saving…' : 'Save'}</button>
	</div>
</form>

<style>
	.editor {
		display: grid;
		gap: 22px;
		max-width: 720px;
		padding: 20px 32px 48px;
	}

	header {
		display: flex;
		align-items: center;
		gap: 16px;
	}

	h1 {
		margin: 0;
		font-size: 22px;
		font-weight: 600;
		letter-spacing: -0.01em;
	}

	fieldset {
		min-width: 0;
		margin: 0;
		padding: 0;
		border: 0;
	}

	fieldset:not(.group) > legend {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
		white-space: nowrap;
	}

	.group {
		display: grid;
		grid-template-columns: 24px minmax(0, 1fr);
		gap: 16px;
		align-items: start;
	}

	.icon {
		padding-top: 30px;
		color: var(--muted);
	}

	.pair {
		display: grid;
		grid-template-columns: 1fr 1fr;
		gap: 12px;
	}

	.wide {
		grid-column: 1 / -1;
	}

	label {
		display: grid;
		gap: 5px;
		color: var(--muted);
		font-size: 13px;
	}

	small {
		color: var(--faint);
		font-size: 12px;
	}

	input,
	select,
	textarea {
		width: 100%;
		min-height: 38px;
		padding: 8px 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
		font-size: 14px;
	}

	textarea {
		resize: vertical;
	}

	input:focus,
	select:focus,
	textarea:focus {
		border-color: var(--accent);
		outline: none;
		background: var(--surface);
	}

	input[aria-invalid='true'] {
		border-color: var(--danger);
		background: var(--danger-soft);
	}

	.birthday {
		display: grid;
		grid-template-columns: 90px minmax(0, 1fr) 150px;
		align-items: end;
		gap: 12px;
	}

	.check {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 38px;
		padding-top: 0;
		color: var(--ink);
		font-size: 14px;
	}

	.check input {
		width: 18px;
		min-height: 0;
		height: 18px;
		accent-color: var(--accent);
	}

	.group:has(.check) .icon {
		padding-top: 9px;
	}

	.error {
		margin: 0;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
		outline: none;
	}

	.actions {
		position: sticky;
		bottom: 0;
		display: flex;
		justify-content: flex-end;
		gap: 10px;
		padding: 12px 0;
		background: linear-gradient(transparent, var(--surface) 30%);
	}

	@media (max-width: 720px) {
		.editor {
			padding: 16px 16px calc(24px + env(safe-area-inset-bottom));
		}

		.pair,
		.birthday {
			grid-template-columns: minmax(0, 1fr);
		}

		input,
		select,
		textarea {
			min-height: 44px;
		}
	}
</style>
