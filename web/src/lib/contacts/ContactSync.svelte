<script lang="ts">
	import type { ContactDto } from '@tagmail/api-types';
	import { contacts, ops, toasts } from '../stores';
	import { api, isDesktop } from '../transport';
	import { errorText } from '../ui/errors';
	import Icon from '../ui/Icon.svelte';
	import { bookName } from './contacts';
	import { contactNote } from './opState';

	/** Where a contact stands with the server: saving, failed or in conflict, with the ways out. */
	let { contact }: { contact: ContactDto } = $props();

	let busy = $state(false);

	const tracked = $derived(ops.contactOp(contact.opId));
	const book = $derived(contacts.book(contact));
	const where = $derived(book ? bookName(book) : 'your address book');
	const kind = $derived(
		tracked?.intent.kind ?? (contact.id < 0 ? 'contact.create' : 'contact.update')
	);
	const note = $derived(
		contactNote('failed', kind, {
			addressbookHref: contact.addressbookHref,
			uid: contact.uid,
			name: contact.name,
			conflict: contact.syncState === 'conflict'
		})
	);

	async function settle(how: 'retry' | 'discard') {
		const opId = contact.opId;
		if (!opId || busy) return;
		busy = true;
		try {
			if (tracked) await (how === 'retry' ? ops.retry(tracked) : ops.discard(tracked));
			else if (how === 'retry') await api.retryOp(opId);
			else await api.discardOp(opId);
			// The desktop's event stream carries no contacts.
			if (isDesktop()) await contacts.load();
		} catch (e) {
			toasts.show(errorText(e), { tone: 'error' });
		} finally {
			busy = false;
		}
	}
</script>

{#if contact.syncState === 'pending'}
	<p class="sync pending" role="status" data-sync="pending">
		<span class="spin" aria-hidden="true"></span>Saving to {where}…
	</p>
{:else if contact.syncState === 'conflict' && note}
	<div class="sync problem" role="alert" data-sync="conflict">
		<span class="glyph" aria-hidden="true"><Icon name="alert" size={18} /></span>
		<div class="text">
			<strong>This contact was also changed somewhere else</strong>
			<span>
				Your edit wasn't saved because the copy in {where} changed at the same time. Below is the server's
				version. Keep yours to write your edit over it, or use the server's version and drop your edit.
			</span>
			<div class="actions">
				<button class="btn primary" disabled={busy} onclick={() => void settle('retry')}>
					{note.retryLabel}
				</button>
				<button class="btn" disabled={busy} onclick={() => void settle('discard')}>
					{note.discardLabel}
				</button>
			</div>
		</div>
	</div>
{:else if contact.syncState === 'failed' && note}
	<div class="sync problem" role="alert" data-sync="failed">
		<span class="glyph" aria-hidden="true"><Icon name="alert" size={18} /></span>
		<div class="text">
			<strong>{note.text}</strong>
			{#if tracked?.error}<span>{tracked.error}</span>{/if}
			<div class="actions">
				<button class="btn primary" disabled={busy} onclick={() => void settle('retry')}>
					<Icon name="sync" size={16} />{note.retryLabel}
				</button>
				<button class="btn" disabled={busy} onclick={() => void settle('discard')}>
					{note.discardLabel}
				</button>
			</div>
		</div>
	</div>
{/if}

<style>
	.sync {
		display: flex;
		align-items: flex-start;
		gap: 10px;
		margin: 0 0 16px;
		padding: 10px 14px;
		border-radius: var(--radius);
		font-size: 13.5px;
	}

	.pending {
		align-items: center;
		width: fit-content;
		padding: 6px 12px;
		border-radius: 999px;
		background: var(--surface-2);
		color: var(--muted);
	}

	.problem {
		background: var(--danger-soft);
		color: var(--ink);
	}

	.glyph {
		flex: none;
		margin-top: 1px;
		color: var(--danger);
	}

	.text {
		display: grid;
		gap: 4px;
	}

	.text span {
		color: var(--ink-2);
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		margin-top: 6px;
	}

	.spin {
		width: 12px;
		height: 12px;
		border: 2px solid currentColor;
		border-right-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.spin {
			animation: none;
		}
	}
</style>
