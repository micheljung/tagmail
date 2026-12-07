<script lang="ts">
	import type { ContactDto } from '@tagmail/api-types';
	import { composer } from '../compose/composer.svelte';
	import { contacts, toasts } from '../stores';
	import Icon from '../ui/Icon.svelte';
	import ContactActivity from './ContactActivity.svelte';
	import ContactAvatar from './ContactAvatar.svelte';
	import ContactSync from './ContactSync.svelte';
	import { birthdayText, bookName, mailQuery, recipientOf } from './contacts';

	let {
		contact,
		onedit,
		ondelete,
		onfavorite
	}: {
		contact: ContactDto;
		onedit: () => void;
		ondelete: () => void;
		onfavorite: () => void;
	} = $props();

	const id = $props.id();
	const emails = $derived(contact.emails.map((e) => e.value));
	const role = $derived([contact.title, contact.org].filter(Boolean).join(' · '));
	const name = $derived(contact.name);
	const book = $derived(contacts.book(contact));
	const readOnly = $derived(book ? !book.writable : false);
	const readOnlyText =
		"This address book is read-only on your server, so its contacts can't be changed here.";

	function write(email: string) {
		composer.open({ to: [recipientOf(contact.name, email)] });
	}

	async function copy(text: string, what: string) {
		try {
			await navigator.clipboard.writeText(text);
			toasts.show(`Copied ${what}`);
		} catch {
			toasts.show(`Couldn't copy ${what}`, { tone: 'error' });
		}
	}

	const labelOf = (label: string | null | undefined) => label?.trim() || null;
	const telOf = (phone: string) => `tel:${phone.replace(/[^\d+]/g, '')}`;
</script>

<article class="detail" aria-labelledby="{id}-name">
	<div class="bar">
		<a class="icon-btn back" href="/contacts" aria-label="Back to contacts">
			<Icon name="back" />
		</a>
		<span class="grow"></span>
		<button
			class="icon-btn star"
			class:on={contact.favorite}
			aria-pressed={contact.favorite}
			aria-label="Favorite"
			title={readOnly
				? readOnlyText
				: contact.favorite
					? 'Remove from favorites'
					: 'Add to favorites'}
			disabled={readOnly}
			onclick={onfavorite}
		>
			<Icon name="star" filled={contact.favorite} />
		</button>
		<button
			class="btn"
			onclick={onedit}
			disabled={readOnly}
			title={readOnly ? readOnlyText : undefined}
		>
			<Icon name="pencil" size={16} />Edit
		</button>
		<button
			class="icon-btn"
			aria-label="Delete contact"
			title={readOnly ? readOnlyText : 'Delete'}
			disabled={readOnly}
			onclick={ondelete}
		>
			<Icon name="trash" />
		</button>
	</div>

	<header class="hero">
		<ContactAvatar {name} seed={contact.emails[0]?.value ?? contact.uid} size={96} />
		<div>
			<h1 id="{id}-name" tabindex="-1">{name}</h1>
			{#if role}<p class="role">{role}</p>{/if}
			{#if book && (contacts.books.length > 1 || readOnly)}
				<p class="book" data-book={book.href}>
					<Icon name="contacts" size={14} />{bookName(book)}{readOnly ? ' · Read only' : ''}
				</p>
			{/if}
		</div>
	</header>

	<ContactSync {contact} />
	{#if readOnly}<p class="readonly">{readOnlyText}</p>{/if}

	{#if emails.length > 0 || contact.phones.length > 0}
		<div class="quick" role="group" aria-label="Quick actions">
			{#if emails.length > 0}
				<button onclick={() => write(emails[0])}>
					<span class="round"><Icon name="mail" /></span>Email
				</button>
				<a href="/search?q={encodeURIComponent(mailQuery(emails))}">
					<span class="round"><Icon name="search" /></span>Search mail
				</a>
			{/if}
			{#if contact.phones.length > 0}
				<a href={telOf(contact.phones[0].value)}>
					<span class="round"><Icon name="phone" /></span>Call
				</a>
			{/if}
		</div>
	{/if}

	<section class="card" aria-labelledby="{id}-details">
		<h2 id="{id}-details">Contact details</h2>
		<ul class="facts">
			{#each contact.emails as e, i (i)}
				<li>
					<Icon name="mail" />
					<span class="value">
						<button class="link" onclick={() => write(e.value)} title="Write to {e.value}">
							{e.value}
						</button>
						{#if labelOf(e.label)}<small>{labelOf(e.label)}</small>{/if}
					</span>
					<button
						class="icon-btn small"
						aria-label="Copy {e.value}"
						title="Copy"
						onclick={() => copy(e.value, e.value)}
					>
						<Icon name="copy" size={18} />
					</button>
				</li>
			{/each}
			{#each contact.phones as p, i (i)}
				<li>
					<Icon name="phone" />
					<span class="value">
						<a href={telOf(p.value)}>{p.value}</a>
						{#if labelOf(p.label)}<small>{labelOf(p.label)}</small>{/if}
					</span>
					<button
						class="icon-btn small"
						aria-label="Copy {p.value}"
						title="Copy"
						onclick={() => copy(p.value, p.value)}
					>
						<Icon name="copy" size={18} />
					</button>
				</li>
			{/each}
			{#each contact.addresses as a, i (i)}
				<li>
					<Icon name="pin" />
					<span class="value">
						<span class="address">{a.value}</span>
						{#if labelOf(a.label)}<small>{labelOf(a.label)}</small>{/if}
					</span>
					<button
						class="icon-btn small"
						aria-label="Copy address {i + 1}"
						title="Copy"
						onclick={() => copy(a.value, 'the address')}
					>
						<Icon name="copy" size={18} />
					</button>
				</li>
			{/each}
			{#if contact.birthday}
				<li>
					<Icon name="cake" />
					<span class="value">
						<span>{birthdayText(contact.birthday)}</span>
						<small>Birthday</small>
					</span>
				</li>
			{/if}
			{#if contact.notes}
				<li>
					<Icon name="note" />
					<span class="value"><span class="notes">{contact.notes}</span></span>
				</li>
			{/if}
			{#if emails.length === 0 && contact.phones.length === 0 && contact.addresses.length === 0 && !contact.birthday && !contact.notes}
				<li class="nothing">
					<span>No details yet.</span>
					{#if !readOnly}<button class="link" onclick={onedit}>Add some</button>{/if}
				</li>
			{/if}
		</ul>
	</section>

	<ContactActivity {emails} />
</article>

<style>
	.detail {
		flex: 1;
		min-height: 0;
		max-width: 760px;
		padding: 12px 32px 48px;
		overflow-y: auto;
	}

	.bar {
		display: flex;
		align-items: center;
		gap: 6px;
		margin-bottom: 4px;
	}

	.grow {
		flex: 1;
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

	.icon-btn.small {
		flex: none;
		width: 36px;
		height: 36px;
		color: var(--muted);
	}

	.star.on {
		color: var(--star);
	}

	.back {
		visibility: hidden;
	}

	.hero {
		display: flex;
		align-items: center;
		gap: 20px;
		margin: 4px 0 20px;
	}

	h1 {
		margin: 0;
		font-size: 26px;
		font-weight: 600;
		letter-spacing: -0.015em;
		overflow-wrap: anywhere;
		outline: none;
	}

	.role {
		margin: 4px 0 0;
		color: var(--muted);
	}

	.book {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		margin: 8px 0 0;
		padding: 2px 10px;
		border-radius: 999px;
		background: var(--surface-2);
		color: var(--ink-2);
		font-size: 12.5px;
		font-weight: 560;
	}

	.readonly {
		margin: 0 0 16px;
		color: var(--muted);
		font-size: 13px;
	}

	.icon-btn:disabled,
	.btn:disabled {
		opacity: 0.45;
		cursor: default;
	}

	.quick {
		display: flex;
		gap: 8px;
		margin-bottom: 20px;
	}

	.quick > * {
		display: grid;
		justify-items: center;
		gap: 6px;
		min-width: 84px;
		padding: 6px 4px;
		border: 0;
		border-radius: 12px;
		background: none;
		color: var(--ink-2);
		font-size: 12.5px;
		font-weight: 560;
		text-decoration: none;
		cursor: pointer;
	}

	.quick > :hover .round {
		filter: brightness(0.96);
		box-shadow: var(--shadow);
	}

	.round {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border-radius: 50%;
		background: var(--accent-soft);
		color: var(--accent);
		transition: box-shadow 140ms var(--ease);
	}

	.card {
		padding: 14px 8px 8px;
		border: 1px solid var(--line);
		border-radius: var(--radius-lg);
	}

	h2 {
		margin: 0 12px 6px;
		font-size: 15px;
		font-weight: 650;
	}

	.facts {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.facts li {
		display: flex;
		align-items: center;
		gap: 16px;
		min-height: 52px;
		padding: 6px 4px 6px 12px;
		color: var(--muted);
	}

	.value {
		display: grid;
		flex: 1;
		justify-items: start;
		min-width: 0;
		color: var(--ink);
	}

	.value > * {
		max-width: 100%;
		overflow-wrap: anywhere;
	}

	.value a {
		color: var(--ink);
		text-decoration: none;
	}

	.value a:hover {
		text-decoration: underline;
	}

	small {
		color: var(--muted);
		font-size: 12px;
		text-transform: capitalize;
	}

	.address,
	.notes {
		white-space: pre-line;
	}

	.link {
		padding: 0;
		border: 0;
		background: none;
		color: var(--accent);
		text-align: left;
		cursor: pointer;
	}

	.value .link {
		color: var(--ink);
	}

	.link:hover {
		text-decoration: underline;
	}

	.nothing {
		gap: 8px;
	}

	@container (max-width: 760px) {
		.back {
			visibility: visible;
		}
	}

	@media (max-width: 720px) {
		.detail {
			padding: 8px 16px calc(32px + env(safe-area-inset-bottom));
		}

		.hero {
			flex-direction: column;
			text-align: center;
		}

		.quick {
			justify-content: center;
		}

		.icon-btn {
			width: 44px;
			height: 44px;
		}

		/* The contact's top bar, like a conversation's: 56 px, icons on the 16 px inset. */
		.bar {
			height: 56px;
			margin: -8px -12px 4px;
		}
	}
</style>
