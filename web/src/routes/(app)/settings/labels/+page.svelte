<script lang="ts">
	import { APP_NAME } from '#lib/document-title.ts';
	import { labelColor } from '#lib/format.ts';
	import { findByName } from '#lib/ops/labels.ts';
	import {
		accounts,
		changedCount,
		changedText,
		deleteConfirmText,
		deleteFolderText,
		deletedText,
		folderJobs,
		folderProgress,
		folderSettings,
		hub,
		isActive,
		nav,
		toasts
	} from '#lib/stores/index.ts';
	import { desktop } from '#lib/desktop/desktop.svelte.ts';
	import { LabelJobs, progress } from '#lib/stores/labelJobs.svelte.ts';
	import {
		ApiError,
		api,
		isDesktop,
		type LabelDto,
		type LabelExportDto,
		type MailboxDto
	} from '#lib/transport/index.ts';
	import { errorText } from '#lib/ui/errors.ts';
	import Icon from '#lib/ui/Icon.svelte';
	import { onMount } from 'svelte';

	const EXPORT_FILE = 'tagmail-labels.json';

	/** Swatches picked to stay legible as chips in light and dark themes. */
	const PALETTE = [
		'#d6453d',
		'#e8833a',
		'#d9a51c',
		'#3d9a50',
		'#1f9c95',
		'#2f7fd6',
		'#4f5bd5',
		'#8a4fd6',
		'#c2468f',
		'#7a7f87'
	];

	let newName = $state('');
	let newColor = $state<string | null>(null);
	let busy = $state<string | null>(null);
	let error = $state<string | null>(null);
	let editing = $state<string | null>(null);
	let draftName = $state('');
	let colorFor = $state<string | null>(null);
	let confirmDelete = $state<string | null>(null);
	let importInput: HTMLInputElement;
	let importErrors = $state<{ name: string; message: string }[]>([]);
	/** Running label jobs; `label_job` change events keep them current. */
	const labelJobs = new LabelJobs(api, nav, (text) => (error = text));

	/** Hidden (housekeeping) folders, listed even while they are not shown. */
	const hidden = $derived(nav.mailboxes.filter((m) => m.hidden));
	/** Folder deletes go to the server: not from the desktop app while offline. */
	const offline = $derived(isDesktop() && desktop.offlineText !== null);
	/** The folder whose delete is being confirmed, with the count to confirm. */
	let confirmFolder = $state<{ id: number; count: number; changed: boolean } | null>(null);

	onMount(() => {
		void nav.load();
		void folderSettings.load();
		void folderJobs.load(true);
		return labelJobs.follow(hub);
	});

	function askDeleteFolder(m: MailboxDto, count = m.messages) {
		error = null;
		confirmFolder = { id: m.id, count, changed: false };
	}

	async function deleteFolder(m: MailboxDto, expectedMessages: number) {
		confirmFolder = null;
		busy = `folder:${m.id}`;
		error = null;
		try {
			const queued = await api.deleteMailbox(m.id, { expectedMessages });
			folderJobs.queued(queued.jobId, m.id);
		} catch (e) {
			if (e instanceof ApiError && e.code === 'changed' && e.messages !== undefined) {
				confirmFolder = { id: m.id, count: e.messages, changed: true };
			} else {
				error = errorText(e);
			}
		} finally {
			busy = null;
		}
	}

	async function create(event: SubmitEvent) {
		event.preventDefault();
		const name = newName.trim();
		if (!name) return;
		if (findByName(nav.labels, name)) {
			error = `A label called “${name}” already exists.`;
			return;
		}
		busy = 'create';
		error = null;
		try {
			const label = await api.createLabel(newColor ? { name, color: newColor } : { name });
			await nav.load();
			newName = '';
			newColor = null;
			toasts.show(`Created label “${label.name}”`);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}

	function startRename(label: LabelDto) {
		editing = label.key;
		draftName = label.name;
		requestAnimationFrame(() =>
			document.querySelector<HTMLInputElement>(`[data-rename="${CSS.escape(label.key)}"]`)?.select()
		);
	}

	async function rename(label: LabelDto) {
		const name = draftName.trim();
		editing = null;
		if (!name || name === label.name) return;
		busy = label.key;
		error = null;
		try {
			await api.updateLabel(label.key, { name });
			await Promise.all([nav.load(), labelJobs.load()]);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}

	async function recolor(label: LabelDto, color: string | null) {
		colorFor = null;
		busy = label.key;
		try {
			await api.updateLabel(label.key, { color: color ?? '' });
			await nav.load();
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}

	async function remove(label: LabelDto) {
		confirmDelete = null;
		busy = label.key;
		error = null;
		try {
			const change = await api.deleteLabel(label.key);
			await Promise.all([nav.load(), labelJobs.load()]);
			toasts.show(deletedText(label, change.deleted));
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}

	async function exportLabels() {
		busy = 'export';
		error = null;
		try {
			const body = JSON.stringify(await api.exportLabels(), null, 2);
			const url = URL.createObjectURL(new Blob([body], { type: 'application/json' }));
			const link = document.createElement('a');
			link.href = url;
			link.download = EXPORT_FILE;
			link.click();
			URL.revokeObjectURL(url);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}

	async function importLabels(file: File) {
		busy = 'import';
		error = null;
		importErrors = [];
		try {
			let parsed: LabelExportDto;
			try {
				parsed = JSON.parse(await file.text()) as LabelExportDto;
			} catch {
				error = `“${file.name}” isn't a label export.`;
				return;
			}
			const r = await api.importLabels(parsed);
			importErrors = r.errors;
			await nav.load();
			toasts.show(
				`Imported labels: ${r.created} created, ${r.updated} updated, ${r.unchanged} unchanged`
			);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = null;
		}
	}
</script>

<svelte:head>
	<title>Labels & folders · {APP_NAME}</title>
</svelte:head>

<div class="settings">
	<h1 tabindex="-1">Labels & folders</h1>
	<p class="lead">
		Labels are IMAP keywords, so they follow your mail into every client that shows them.
	</p>

	{#if error}<p class="error" role="alert">{error}</p>{/if}

	<section aria-labelledby="folders-title">
		<h2 id="folders-title">Folders</h2>
		<label class="check">
			<input
				type="checkbox"
				checked={folderSettings.showHidden}
				onchange={(e) => void folderSettings.setShowHidden(e.currentTarget.checked)}
			/>
			<span>Show hidden folders</span>
		</label>
		<p class="muted">
			Housekeeping folders such as Templates stay out of the folder list and “Move to”. This applies
			on every device.
		</p>
	</section>

	{#if hidden.length > 0}
		<section aria-labelledby="hidden-title">
			<h2 id="hidden-title">Hidden folders</h2>
			{#each [...new Set(hidden.map((m) => m.accountId))] as account (account)}
				{@const name = accounts.name(account)}
				{#if accounts.multi}<h3 class="account">{name}</h3>{/if}
				<ul
					class="items"
					aria-label={accounts.multi ? `Hidden folders of ${name}` : 'Hidden folders'}
				>
					{#each hidden.filter((m) => m.accountId === account) as m (m.id)}
						{@const job = folderJobs.jobFor(m)}
						{@const running = !!job && isActive(job)}
						<li data-folder={m.id}>
							<Icon name="folder" />
							<div class="what">
								<strong>{m.path}</strong>
								<span class="muted small">
									{m.messages === 1 ? '1 message' : `${m.messages} messages`}
								</span>
								{#if job}
									{@const p = folderProgress(job)}
									<span class="job" class:failed={!running} role="status">
										{p.text}
										{#if running}
											<progress max={p.total || 1} value={p.done} aria-label="Progress"></progress>
										{/if}
									</span>
								{/if}
							</div>
							{#if confirmFolder?.id === m.id}
								{@const count = confirmFolder.count}
								<span class="confirm" role="alert">
									{#if confirmFolder.changed}{changedText(count)}{/if}
									{deleteFolderText(m.path, count)}
								</span>
								<button class="btn danger" onclick={() => deleteFolder(m, count)}>Delete</button>
								<button class="btn" onclick={() => (confirmFolder = null)}>Keep</button>
							{:else if !offline}
								{@const retry = job?.phase === 'failed' ? changedCount(job.error) : null}
								<button
									class="btn danger"
									onclick={() => askDeleteFolder(m, retry ?? m.messages)}
									disabled={busy === `folder:${m.id}` || running}
								>
									{retry !== null ? 'Try again' : 'Delete folder'}
								</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/each}
		</section>
	{/if}

	<section aria-labelledby="new-title">
		<h2 id="new-title">New label</h2>
		<form class="add" onsubmit={create}>
			<input
				bind:value={newName}
				placeholder="Label name"
				aria-label="New label name"
				maxlength="120"
			/>
			<div class="swatches" role="radiogroup" aria-label="New label color">
				<button
					type="button"
					class="swatch auto"
					role="radio"
					aria-checked={newColor === null}
					aria-label="Automatic color"
					onclick={() => (newColor = null)}
				></button>
				{#each PALETTE as c (c)}
					<button
						type="button"
						class="swatch"
						role="radio"
						aria-checked={newColor === c}
						aria-label="Color {c}"
						style:--c={c}
						onclick={() => (newColor = c)}
					></button>
				{/each}
			</div>
			<button class="btn primary" type="submit" disabled={busy === 'create' || !newName.trim()}>
				<Icon name="plus" size={16} />Create
			</button>
		</form>
	</section>

	<section aria-labelledby="transfer-title">
		<h2 id="transfer-title">Export and import</h2>
		<p class="muted">
			Move label names and colors to another Tagmail server. Importing adds missing labels and
			updates colors; it never renames or deletes.
		</p>
		<div class="transfer">
			<button class="btn" onclick={exportLabels} disabled={busy !== null}>Export labels</button>
			<button class="btn" onclick={() => importInput.click()} disabled={busy !== null}>
				Import labels…
			</button>
			<input
				bind:this={importInput}
				class="sr-only"
				type="file"
				accept="application/json,.json"
				tabindex="-1"
				aria-label="Label export file"
				onchange={() => {
					const file = importInput.files?.[0];
					importInput.value = '';
					if (file) void importLabels(file);
				}}
			/>
		</div>
		{#if importErrors.length > 0}
			<ul class="import-errors" role="alert">
				{#each importErrors as e (e.name)}<li><strong>{e.name}</strong>: {e.message}</li>{/each}
			</ul>
		{/if}
	</section>

	<section aria-labelledby="labels-title">
		<h2 id="labels-title">Your labels</h2>
		{#if !nav.loaded}
			<p class="muted">Loading…</p>
		{:else if nav.labels.length === 0}
			<p class="muted">No labels yet. Create one above or press <kbd>l</kbd> on a conversation.</p>
		{:else}
			<ul class="items">
				{#each nav.labels as label (label.key)}
					{@const job = labelJobs.jobFor(label.key)}
					{@const running = labelJobs.jobsFor(label.key)}
					<li data-label={label.key}>
						<div class="pick">
							<button
								class="tag"
								style:--c={labelColor(label.key, label.color)}
								aria-label="Color of {label.name}"
								aria-expanded={colorFor === label.key}
								onclick={() => (colorFor = colorFor === label.key ? null : label.key)}
							></button>
							{#if colorFor === label.key}
								<div class="pop" role="radiogroup" aria-label="Color of {label.name}">
									<button
										type="button"
										class="swatch auto"
										role="radio"
										aria-checked={label.color === null}
										aria-label="Automatic color"
										onclick={() => recolor(label, null)}
									></button>
									{#each PALETTE as c (c)}
										<button
											type="button"
											class="swatch"
											role="radio"
											aria-checked={label.color === c}
											aria-label="Color {c}"
											style:--c={c}
											onclick={() => recolor(label, c)}
										></button>
									{/each}
								</div>
							{/if}
						</div>
						<div class="what">
							{#if editing === label.key}
								<input
									class="rename"
									data-rename={label.key}
									bind:value={draftName}
									aria-label="New name for {label.name}"
									onkeydown={(e) => {
										if (e.key === 'Enter') void rename(label);
										else if (e.key === 'Escape') {
											e.stopPropagation();
											editing = null;
										}
									}}
									onblur={() => void rename(label)}
								/>
							{:else}
								<strong>{label.name}</strong>
							{/if}
							{#if job}
								{@const p = progress(running)}
								<span class="job" role="status">
									{job.kind === 'rename' ? 'Renaming' : 'Deleting'} on the server · {p.text}
									<progress max={p.total || 1} value={p.done} aria-label="Progress"></progress>
								</span>
							{/if}
						</div>
						{#if confirmDelete === label.key}
							{@const text = deleteConfirmText(label, nav.labels)}
							<span class="confirm" role="alert">{text.question} {text.detail}</span>
							<button class="btn danger" onclick={() => remove(label)}>Delete</button>
							<button class="btn" onclick={() => (confirmDelete = null)}>Keep</button>
						{:else}
							<button
								class="btn"
								onclick={() => startRename(label)}
								disabled={busy === label.key || !!job}
							>
								Rename
							</button>
							<button
								class="btn danger"
								onclick={() => (confirmDelete = label.key)}
								disabled={busy === label.key || !!job}
							>
								Delete
							</button>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<style>
	.settings {
		height: 100%;
		padding: 28px 36px 48px;
		overflow-y: auto;
	}

	h1 {
		margin: 0;
		font-size: 24px;
		font-weight: 600;
		letter-spacing: -0.015em;
		outline: none;
	}

	.lead {
		margin: 6px 0 26px;
		color: var(--muted);
	}

	section {
		max-width: 820px;
		margin-bottom: 30px;
	}

	h2 {
		margin: 0 0 10px;
		font-size: 15px;
		font-weight: 650;
	}

	.add {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 12px;
	}

	.add input,
	.rename {
		width: min(280px, 100%);
		height: 36px;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 999px;
		background: var(--surface-2);
	}

	.swatches,
	.pop {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}

	.swatch {
		width: 22px;
		height: 22px;
		padding: 0;
		border: 2px solid transparent;
		border-radius: 50%;
		background: var(--c);
		box-shadow: inset 0 0 0 2px var(--surface);
		cursor: pointer;
	}

	.swatch.auto {
		background: conic-gradient(#d6453d, #d9a51c, #3d9a50, #2f7fd6, #8a4fd6, #d6453d);
	}

	.swatch[aria-checked='true'] {
		border-color: var(--ink);
	}

	.items {
		margin: 0;
		padding: 0;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		list-style: none;
	}

	.items li {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 12px 16px;
		border-bottom: 1px solid var(--line);
	}

	.items li:last-child {
		border-bottom: 0;
	}

	.pick {
		position: relative;
	}

	.tag {
		display: block;
		width: 26px;
		height: 18px;
		padding: 0;
		border: 0;
		clip-path: polygon(7px 0, 100% 0, 100% 100%, 7px 100%, 0 50%);
		border-radius: 0 4px 4px 0;
		background: var(--c);
		cursor: pointer;
	}

	.pop {
		position: absolute;
		top: 28px;
		left: -8px;
		z-index: 5;
		width: 168px;
		padding: 10px;
		border: 1px solid var(--line);
		border-radius: 12px;
		background: var(--surface-raised);
		box-shadow: var(--shadow-lg);
	}

	.what {
		display: grid;
		flex: 1;
		gap: 4px;
		min-width: 0;
	}

	.what strong {
		overflow: hidden;
		font-weight: 600;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.job {
		display: flex;
		align-items: center;
		gap: 8px;
		color: var(--muted);
		font-size: 12.5px;
	}

	.job.failed {
		color: var(--danger);
	}

	.small {
		font-size: 12.5px;
	}

	h3.account {
		margin: 14px 0 8px;
		color: var(--ink-2);
		font-size: 13px;
		font-weight: 600;
	}

	.job progress {
		width: 120px;
		height: 4px;
		accent-color: var(--accent);
	}

	.transfer {
		display: flex;
		flex-wrap: wrap;
		gap: 10px;
		margin-top: 10px;
	}

	.import-errors {
		margin: 10px 0 0;
		color: var(--danger);
		font-size: 13px;
	}

	.confirm {
		color: var(--danger);
		font-size: 13px;
	}

	.muted {
		color: var(--muted);
	}

	label.check {
		display: flex;
		align-items: center;
		gap: 10px;
	}

	.error {
		max-width: 820px;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
	}

	@media (max-width: 720px) {
		.settings {
			padding: 20px 16px 40px;
		}

		.items li {
			flex-wrap: wrap;
		}
	}
</style>
