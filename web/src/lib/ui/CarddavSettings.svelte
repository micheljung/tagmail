<script lang="ts">
	import type {
		CarddavDiscoveryDto,
		CarddavSettingsDto,
		CarddavSettingsInputDto,
		CarddavStatusDto
	} from '@tagmail/api-types';
	import { bookName } from '../contacts/contacts';
	import { contacts, toasts } from '../stores';
	import { api } from '../transport';
	import { errorText } from './errors';
	import Icon from './Icon.svelte';

	let { accountId }: { accountId: number } = $props();

	const STATUS_TEXT: Record<CarddavStatusDto, string> = {
		unconfigured: 'Not connected',
		needs_confirmation: 'Waiting for you to confirm the server',
		ok: 'Connected',
		error: 'Failing'
	};

	let settings = $state<CarddavSettingsDto | null>(null);
	let loadedFor = $state<number | null>(null);
	let url = $state('');
	let username = $state('');
	let password = $state('');
	let allowInsecure = $state(false);
	let busy = $state<string | null>(null);
	let error = $state<string | null>(null);
	let pendingHost = $state<string | null>(null);
	let dialog = $state<HTMLDialogElement>();

	const mine = $derived(contacts.booksOf(accountId));
	const writable = $derived(mine.filter((b) => b.writable));
	const credentialChanged = $derived(
		settings !== null &&
			(username.trim() !== (settings.username ?? '') || url.trim() !== (settings.url ?? ''))
	);
	const passwordRequired = $derived(
		username.trim() !== '' && !password && (!settings?.hasPassword || credentialChanged)
	);
	/** Discovery found the server; until then the form offers to connect. */
	const connected = $derived(settings?.status === 'ok' || settings?.status === 'error');

	$effect(() => {
		if (loadedFor === accountId) return;
		loadedFor = accountId;
		settings = null;
		void load(accountId);
	});

	$effect(() => {
		if (!dialog) return;
		if (pendingHost && !dialog.open) dialog.showModal();
		else if (!pendingHost && dialog.open) dialog.close();
	});

	function fill(s: CarddavSettingsDto) {
		settings = s;
		url = s.url ?? '';
		username = s.username ?? '';
		password = '';
		allowInsecure = s.allowInsecure;
	}

	async function load(id: number) {
		await run('load', async () => {
			const [s] = await Promise.all([
				api.carddavSettings(id),
				contacts.load().catch(() => undefined)
			]);
			if (loadedFor === id) fill(s);
		});
	}

	async function run(key: string, work: () => Promise<void>): Promise<boolean> {
		busy = key;
		error = null;
		try {
			await work();
			return true;
		} catch (e) {
			error = errorText(e);
			return false;
		} finally {
			busy = null;
		}
	}

	function connectionChange(): Partial<CarddavSettingsInputDto> {
		return {
			url: url.trim() || null,
			username: username.trim() || null,
			allowInsecure,
			...(password ? { password } : {})
		};
	}

	async function put(change: Partial<CarddavSettingsInputDto>) {
		const s = settings;
		if (!s) return false;
		const body = {
			url: s.url,
			username: s.username,
			allowInsecure: s.allowInsecure,
			defaultAddressbookHref: s.defaultAddressbookHref,
			...change
		} satisfies CarddavSettingsInputDto;
		return run('save', async () => fill(await api.saveCarddavSettings(accountId, body)));
	}

	function save(event: SubmitEvent) {
		event.preventDefault();
		return put(connectionChange()).then((ok) => ok && toasts.show('Saved contacts settings'));
	}

	async function discover() {
		if (!settings) return;
		if (credentialChanged || allowInsecure !== settings.allowInsecure || password) {
			if (passwordRequired || !(await put(connectionChange()))) return;
		}
		await run('discover', async () => {
			await takeDiscovery(await api.discoverCarddav(accountId));
		});
	}

	async function takeDiscovery(found: CarddavDiscoveryDto) {
		fill(await api.carddavSettings(accountId));
		if (found.status === 'needs_confirmation') {
			pendingHost = found.host;
			return;
		}
		pendingHost = null;
		await contacts.load().catch(() => undefined);
		if (found.status === 'ok') {
			const n = found.addressbooks.length;
			toasts.show(
				n === 0
					? 'Connected, but the server has no address book yet'
					: `Connected ${n === 1 ? '1 address book' : `${n} address books`}`
			);
		}
	}

	async function confirmHost() {
		const host = pendingHost;
		if (!host) return;
		await run('confirm', async () => {
			await takeDiscovery(await api.confirmCarddavHost(accountId, host));
		});
		pendingHost = null;
	}

	function setDefault(href: string) {
		void run('default', async () => {
			await contacts.patchBook({ accountId, href, default: true });
			if (settings) fill(await api.carddavSettings(accountId));
		});
	}

	function setVisible(href: string, visible: boolean) {
		void run('book', () => contacts.patchBook({ accountId, href, visible }));
	}
</script>

<section aria-labelledby="carddav-title" class="carddav">
	<h2 id="carddav-title">Contacts</h2>
	{#if error}<p class="error" role="alert">{error}</p>{/if}
	{#if !settings}
		<p class="muted">{busy === 'load' ? 'Loading…' : 'Contacts settings are not available.'}</p>
	{:else}
		{#if !connected}
			<p class="lead">
				Tagmail keeps your contacts in your provider's address book (CardDAV), so they stay the same
				on your phone and in other apps. Connect finds the address books of this account.
			</p>
		{/if}
		<dl class="facts" aria-label="Contacts status">
			<div>
				<dt>Status</dt>
				<dd data-carddav-status={settings.status}>
					<span class="dot" data-status={settings.status}></span>{STATUS_TEXT[settings.status]}
				</dd>
			</div>
			{#if settings.confirmedHost}
				<div>
					<dt>Server</dt>
					<dd>{settings.confirmedHost}</dd>
				</div>
			{/if}
		</dl>
		{#if settings.lastError}<p class="last-error">{settings.lastError}</p>{/if}

		<form class="fields" onsubmit={save} aria-label="Address book server">
			<label class="wide">
				<span>Address book server URL</span>
				<input
					bind:value={url}
					placeholder="Found automatically from your address"
					spellcheck="false"
					autocomplete="off"
				/>
			</label>
			<label>
				<span>Login (if not your mail login)</span>
				<input
					bind:value={username}
					placeholder="Same as mail"
					spellcheck="false"
					autocomplete="off"
				/>
			</label>
			<label>
				<span>Address book password</span>
				<input
					type="password"
					bind:value={password}
					placeholder={username.trim() === ''
						? 'Mail password'
						: settings.hasPassword && !credentialChanged
							? 'Unchanged'
							: ''}
					autocomplete="new-password"
					disabled={username.trim() === ''}
				/>
				{#if passwordRequired}
					<small>Enter the password again; it is not kept when the login or URL changes</small>
				{/if}
			</label>
			<label class="check wide">
				<input type="checkbox" bind:checked={allowInsecure} />
				<span>Allow an unencrypted (http) connection</span>
			</label>
			{#if allowInsecure}
				<p class="warning wide" role="alert">
					<Icon name="alert" size={16} />Your login and contacts can be read on the network. Use
					this only on a trusted local network.
				</p>
			{/if}
			<div class="actions wide">
				{#if connected}
					<button class="btn primary" type="submit" disabled={busy !== null || passwordRequired}>
						Save contacts
					</button>
					<button
						class="btn"
						type="button"
						onclick={discover}
						disabled={busy !== null || passwordRequired}
					>
						<Icon name="sync" size={16} />{busy === 'discover' ? 'Looking…' : 'Discover again'}
					</button>
				{:else}
					<button
						class="btn primary"
						type="button"
						onclick={discover}
						disabled={busy !== null || passwordRequired}
					>
						<Icon name="contacts" size={16} />{busy === 'discover'
							? 'Looking for address books…'
							: 'Connect address book'}
					</button>
				{/if}
			</div>
		</form>

		{#if mine.length > 0}
			<div class="block">
				<h3>Address books</h3>
				{#if writable.length > 0}
					<label class="default">
						<span>New contacts go to</span>
						<select
							value={settings.defaultAddressbookHref ??
								writable.find((b) => b.isDefault)?.href ??
								''}
							disabled={busy !== null}
							onchange={(e) => setDefault(e.currentTarget.value)}
							aria-label="Default address book"
						>
							{#if !writable.some((b) => b.isDefault)}<option value="" disabled>
									Choose…
								</option>{/if}
							{#each writable as b (b.href)}
								<option value={b.href}>{bookName(b)}</option>
							{/each}
						</select>
					</label>
				{/if}
				<ul class="items" aria-label="Address books">
					{#each mine as b (b.href)}
						{@const n = contacts.count(b)}
						<li data-addressbook={b.href}>
							<span class="what">
								<strong>{bookName(b)}</strong>
								<span class="muted">
									{n === 1 ? '1 contact' : `${n} contacts`}{b.writable ? '' : ' · Read only'}
								</span>
							</span>
							{#if b.isDefault}<span class="badge">Default</span>{/if}
							<label class="check">
								<input
									type="checkbox"
									checked={b.visible}
									onchange={(e) => setVisible(b.href, e.currentTarget.checked)}
								/>
								<span>Show</span>
							</label>
						</li>
					{/each}
				</ul>
			</div>
		{:else if settings.status === 'ok'}
			<p class="muted block">
				The server has no address book for this account yet. Create one in your provider's webmail,
				then choose Discover again.
			</p>
		{/if}
	{/if}
</section>

<dialog
	bind:this={dialog}
	aria-labelledby="carddav-host-title"
	data-carddav="confirm-host"
	onclose={() => (pendingHost = null)}
>
	<h2 id="carddav-host-title">
		Send your {settings?.username ? 'address book' : 'mail'} login to {pendingHost}?
	</h2>
	<p>
		This address book server is on <strong data-host>{pendingHost}</strong>, not your mail domain.
		Confirming sends your {settings?.username ? 'address book' : 'mail'} username and password to it.
	</p>
	<p>Only continue if you recognise this host.</p>
	<div class="actions end">
		<button class="btn" type="button" onclick={() => (pendingHost = null)}>Cancel</button>
		<button class="btn primary" type="button" disabled={busy !== null} onclick={confirmHost}>
			Send login to {pendingHost}
		</button>
	</div>
</dialog>

<style>
	.carddav {
		max-width: 820px;
		margin-bottom: 30px;
	}

	h2 {
		margin: 0 0 10px;
		font-size: 15px;
		font-weight: 650;
	}

	h3 {
		margin: 0 0 6px;
		font-size: 14px;
		font-weight: 650;
	}

	.lead {
		max-width: 640px;
		margin: 0 0 14px;
		color: var(--muted);
	}

	.facts {
		display: grid;
		gap: 6px;
		margin: 0 0 14px;
	}

	.facts div {
		display: flex;
		gap: 12px;
		font-size: 14px;
	}

	dt {
		width: 100px;
		color: var(--muted);
	}

	dd {
		margin: 0;
	}

	.dot {
		display: inline-block;
		width: 8px;
		height: 8px;
		margin-right: 8px;
		border-radius: 50%;
		background: var(--faint);
	}

	.dot[data-status='ok'] {
		background: var(--ok);
	}

	.dot[data-status='error'] {
		background: var(--danger);
	}

	.dot[data-status='needs_confirmation'] {
		background: var(--star);
	}

	.last-error,
	.error {
		margin: 0 0 14px;
		padding: 8px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
		font-size: 13px;
	}

	.fields {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 14px 16px;
		max-width: 640px;
	}

	.wide {
		grid-column: 1 / -1;
	}

	label {
		display: grid;
		gap: 5px;
		min-width: 0;
		color: var(--muted);
		font-size: 13px;
	}

	label.check {
		display: flex;
		align-items: center;
		gap: 8px;
		color: var(--ink);
	}

	input:not([type='checkbox']),
	select {
		height: 36px;
		padding: 0 12px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--ink);
		font-size: 14px;
	}

	input:disabled {
		opacity: 0.55;
	}

	small {
		color: var(--muted);
	}

	.warning {
		display: flex;
		align-items: flex-start;
		gap: 8px;
		margin: 0;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
		font-size: 13px;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 10px;
	}

	.actions.end {
		justify-content: flex-end;
		margin-top: 16px;
	}

	.block {
		margin-top: 22px;
	}

	.default {
		max-width: 320px;
		margin-bottom: 12px;
	}

	.items {
		margin: 0;
		padding: 0;
		overflow: hidden;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		list-style: none;
	}

	.items li {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 10px 16px;
		border-bottom: 1px solid var(--line);
	}

	.items li:last-child {
		border-bottom: 0;
	}

	.what {
		display: grid;
		flex: 1;
		min-width: 0;
	}

	.what strong {
		overflow: hidden;
		font-weight: 600;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.badge {
		padding: 3px 10px;
		border-radius: 999px;
		background: var(--accent-soft);
		color: var(--accent);
		font-size: 12px;
		font-weight: 650;
	}

	.muted {
		color: var(--muted);
		font-size: 13px;
	}

	dialog {
		width: min(460px, calc(100vw - 32px));
		padding: 20px 24px;
		border: 1px solid var(--line);
		border-radius: var(--radius-lg);
		background: var(--surface-raised);
		color: var(--ink);
		box-shadow: var(--shadow-lg);
	}

	dialog::backdrop {
		background: rgb(8 10 14 / 0.45);
	}

	@media (prefers-color-scheme: dark) {
		dialog::backdrop {
			background: rgb(0 0 0 / 0.7);
		}
	}

	dialog h2 {
		margin: 0 0 8px;
		font-size: 18px;
		font-weight: 650;
		overflow-wrap: anywhere;
	}

	dialog strong {
		overflow-wrap: anywhere;
	}

	@media (max-width: 720px) {
		.fields {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
